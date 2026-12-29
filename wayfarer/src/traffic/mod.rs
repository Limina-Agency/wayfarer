//! Traffic speeds: per-request speeds for a peak-hour or off-peak study.
//!
//! A [`TrafficSpeeds`] document is a list of rules. Each rule selects edges
//! (by road class, OSM `highway` value, an area or line projected like an
//! overlay, package edge ids, or OSM way ids) and gives them a speed in km/h
//! or a factor of the speed the profile would drive there, optionally only in
//! weekly time bands in the package's local time:
//!
//! ```json
//! {
//!   "format": "wayfarer-traffic-speeds", "formatVersion": 1,
//!   "name": "Weekday peaks",
//!   "rules": [
//!     { "id": "am-peak", "roadClasses": ["primary", "secondary"], "factor": 0.55,
//!       "times": [{ "days": "Mo-Fr", "start": "07:00", "end": "09:30" }] },
//!     { "id": "old-town", "speedKph": 15,
//!       "geometry": { "kind": "polygon", "points": [
//!         { "lat": 50.064, "lng": 19.931 }, { "lat": 50.064, "lng": 19.943 },
//!         { "lat": 50.057, "lng": 19.943 }, { "lat": 50.057, "lng": 19.931 }] } }
//!   ]
//! }
//! ```
//!
//! - **One evaluation time.** A request's rules are evaluated once, at its
//!   evaluation time (`departureAtMs`, or the costing options'
//!   `conditionalRestrictionEvalAtMs`), as its overlay windows and
//!   conditional restrictions are: a long trip keeps the speeds of its
//!   departure. Evaluating them along the route is the time-dependent
//!   routing follow-up (`FEAT-W1`). A request whose document has time bands
//!   and that sets no time is refused; the engine never reads the clock.
//! - **Time bands** are local times in the package's time zone
//!   ([`crate::RoutingEngine::time_zone`]; UTC for a package compiled without
//!   one). `days` are OSM-style weekdays (`Mo-Fr`, `Sa,Su`; all week when
//!   absent). A band whose `end` is not after its `start` runs past
//!   midnight, and its days name the day it starts on: `Fr 22:00-02:00`
//!   holds on Saturday at 01:00, not on Friday at 01:00.
//! - **Selectors** of one rule must all match (primary roads *inside* an
//!   area); a rule needs at least one. Edge ids are package-specific: with
//!   `datasetHash` they apply only on that package (elsewhere they are
//!   reported as unresolved). OSM way ids survive recompiles, but edges the
//!   compiler joined from several ways name no way.
//! - **Precedence.** Of the active rules selecting one edge, the last one in
//!   the document sets its speed, so a specific rule after a general one is
//!   an exception to it. A speed the request already sets on the edge (an
//!   overlay, `edgeSpeedOverrides`) and the rule's: the slower stands.
//! - **Profiles.** A rule applies to `profiles`, by default the motor
//!   vehicles (`default`, `wheeled`, `tracked`, `emergency`, `truck`).
//! - **Exactness.** The speeds become the request's speed overrides, which
//!   every search costs exactly: a slower speed only raises costs, so the
//!   CCH potentials stay admissible; a faster one (a factor above 1) is a
//!   discount gate, or scales the bounds, as a discount overlay is.
//!
//! [`crate::RoutingEngine::bind_traffic_speeds`] resolves a document's
//! selectors on a package once, so a matrix or isochrone study reuses the
//! [`BoundTrafficSpeeds`] cheaply, and reports the selectors it could not
//! resolve. A request carries either through [`TrafficSpeedsRef`]: a JSON
//! request inlines the document (bound per request).

use std::collections::BTreeMap;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use wayfarer_package::time_zone::PosixTimeZone;
use wayfarer_package::{RoadType, format::EDGE_FLAG_SHAPE_REVERSED, format::road_type_from_rank};

use crate::costing::{CostingPolicy, EdgeCostDecision};
use crate::overlay::project_route_overlay_geometry;
use crate::trip::{MAX_ROUTE_OVERLAY_SPEED_KPH, MAX_ROUTE_PROJECTION_DISTANCE_M, invalid_point};
use crate::types::{GeoPoint, MobilityProfile, RouteError, RouteOptions};
use crate::{RouteOverlayGeometryKind, RoutingEngine};

mod csv;
#[cfg(test)]
mod tests;

/// The `format` of a traffic speeds document.
pub const TRAFFIC_SPEEDS_FORMAT: &str = "wayfarer-traffic-speeds";
/// The traffic speeds format version this crate reads and writes.
pub const TRAFFIC_SPEEDS_FORMAT_VERSION: u32 = 1;
/// The most rules one document may hold.
pub const MAX_TRAFFIC_SPEED_RULES: usize = 200_000;
/// The most edge ids and OSM way ids one document may name, over all its
/// rules.
pub const MAX_TRAFFIC_SPEED_IDS: usize = 2_000_000;
/// The largest speed factor a rule may give.
pub const MAX_TRAFFIC_SPEED_FACTOR: f64 = 10.0;
/// The most time bands one rule may have.
pub const MAX_TRAFFIC_SPEED_BANDS: usize = 64;
/// The longest string (an id, a name, a `highway` value) a document may hold,
/// in bytes.
const MAX_STRING_BYTES: usize = 256;

/// A traffic speeds document (see the [module docs](self)).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrafficSpeeds {
    /// [`TRAFFIC_SPEEDS_FORMAT`] when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// [`TRAFFIC_SPEEDS_FORMAT_VERSION`] when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_version: Option<u32>,
    /// A label for reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The dataset hash of the package the rules' `edgeIds` name: on another
    /// package they are not applied. Absent: edge ids apply on any package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_hash: Option<String>,
    pub rules: Vec<TrafficSpeedRule>,
}

/// One rule: which edges, what speed, and when.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrafficSpeedRule {
    /// A label for reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Edges of these road classes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub road_classes: Vec<RoadType>,
    /// Edges whose OSM `highway` value is one of these (`trunk`,
    /// `primary_link`, …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highways: Vec<String>,
    /// Edges an area or line covers, projected as an overlay's geometry is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<TrafficSpeedGeometry>,
    /// These package edges (see [`TrafficSpeeds::dataset_hash`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edge_ids: Vec<u64>,
    /// Edges on these OSM ways.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub osm_way_ids: Vec<i64>,
    /// Only edges running this way along their OSM way's drawing direction.
    #[serde(default, skip_serializing_if = "TrafficDirection::is_both")]
    pub direction: TrafficDirection,
    /// The speed on the selected edges, km/h (up to 300). Exactly one of
    /// `speedKph` and `factor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_kph: Option<f64>,
    /// The speed as a factor of the speed the request's profile would
    /// otherwise drive on each edge (0.5: half as fast; above 1: faster, up
    /// to 10, and never above 300 km/h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<f64>,
    /// The profiles the rule applies to; empty: the motor vehicles
    /// (`default`, `wheeled`, `tracked`, `emergency`, `truck`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<MobilityProfile>,
    /// When the rule holds, in the package's local time; empty: always.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub times: Vec<TrafficTimeBand>,
}

/// A rule's area or line (see [`TrafficSpeedRule::geometry`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrafficSpeedGeometry {
    pub kind: RouteOverlayGeometryKind,
    pub points: Vec<GeoPoint>,
    /// How far from a point or line an edge may lie, metres (default 20;
    /// a polygon selects the edges inside or crossing it).
    #[serde(default = "default_projection_distance_m")]
    pub projection_distance_m: u32,
}

fn default_projection_distance_m() -> u32 {
    20
}

/// Which way along its OSM way an edge must run (see
/// [`TrafficSpeedRule::direction`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TrafficDirection {
    #[default]
    Both,
    /// Along the way's drawing direction.
    Forward,
    /// Against it.
    Backward,
}

impl TrafficDirection {
    fn is_both(&self) -> bool {
        *self == Self::Both
    }
}

/// A weekly time band in the package's local time (see the
/// [module docs](self)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrafficTimeBand {
    /// Weekdays the band starts on, OSM style: `Mo-Fr`, `Sa,Su`, `Mo,We-Fr`.
    /// Absent: every day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<String>,
    /// `HH:MM`, from `00:00` to `23:59`.
    pub start: String,
    /// `HH:MM`, from `00:00` to `24:00`; not after `start`: the band runs
    /// past midnight into the next day.
    pub end: String,
}

impl TrafficTimeBand {
    /// A band on `days` (`None`: every day) from `start` to `end`.
    pub fn new(days: Option<&str>, start: &str, end: &str) -> Self {
        Self {
            days: days.map(str::to_string),
            start: start.to_string(),
            end: end.to_string(),
        }
    }
}

/// Why a traffic speeds document was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TrafficSpeedsError {
    /// The document breaks a rule of the format; `rule` is the rule's
    /// index, when one rule is at fault.
    #[error("traffic speeds{}: {reason}", rule.map(|rule| format!(", rule {rule}")).unwrap_or_default())]
    Invalid { rule: Option<usize>, reason: String },
    /// The JSON form could not be read.
    #[error("traffic speeds JSON: {0}")]
    Json(String),
    /// The CSV form could not be read; `line` counts from 1.
    #[error("traffic speeds CSV, line {line}: {reason}")]
    Csv { line: usize, reason: String },
}

fn invalid(rule: Option<usize>, reason: impl Into<String>) -> TrafficSpeedsError {
    TrafficSpeedsError::Invalid {
        rule,
        reason: reason.into(),
    }
}

impl TrafficSpeeds {
    /// A document of `rules`.
    pub fn new(rules: Vec<TrafficSpeedRule>) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    /// Reads and validates the JSON form.
    pub fn from_json(text: &str) -> Result<Self, TrafficSpeedsError> {
        let speeds: Self = serde_json::from_str(text)
            .map_err(|error| TrafficSpeedsError::Json(error.to_string()))?;
        speeds.validate()?;
        Ok(speeds)
    }

    /// Reads and validates the CSV form: a header row, then one rule per
    /// row (see `docs/time-of-day.md`). Columns, in any order:
    /// `id`, `road_class`, `highway`, `edge_id`, `osm_way_id`, `direction`,
    /// `speed_kph`, `factor`, `profiles`, `days`, `start`, `end`; a cell may
    /// list several values separated by `;` or `|`. Lines starting with `#`
    /// and blank lines are skipped.
    pub fn from_csv(text: &str) -> Result<Self, TrafficSpeedsError> {
        let speeds = csv::parse(text)?;
        speeds.validate()?;
        Ok(speeds)
    }

    /// Checks the document against the format: its format and version when
    /// present, at most [`MAX_TRAFFIC_SPEED_RULES`] rules and
    /// [`MAX_TRAFFIC_SPEED_IDS`] ids, and each rule (a selector, exactly one
    /// of a speed up to 300 km/h and a factor in (0, 10], valid geometry and
    /// time bands).
    pub fn validate(&self) -> Result<(), TrafficSpeedsError> {
        if self
            .format
            .as_deref()
            .is_some_and(|format| format != TRAFFIC_SPEEDS_FORMAT)
        {
            return Err(invalid(
                None,
                format!("format must be {TRAFFIC_SPEEDS_FORMAT:?}"),
            ));
        }
        if self
            .format_version
            .is_some_and(|version| version != TRAFFIC_SPEEDS_FORMAT_VERSION)
        {
            return Err(invalid(
                None,
                format!("formatVersion must be {TRAFFIC_SPEEDS_FORMAT_VERSION}"),
            ));
        }
        for value in self.name.iter().chain(&self.dataset_hash) {
            check_string(None, value)?;
        }
        if self.rules.len() > MAX_TRAFFIC_SPEED_RULES {
            return Err(invalid(
                None,
                format!("more than {MAX_TRAFFIC_SPEED_RULES} rules"),
            ));
        }
        let ids = self
            .rules
            .iter()
            .map(|rule| rule.edge_ids.len() + rule.osm_way_ids.len())
            .fold(0usize, usize::saturating_add);
        if ids > MAX_TRAFFIC_SPEED_IDS {
            return Err(invalid(
                None,
                format!("more than {MAX_TRAFFIC_SPEED_IDS} edge and way ids"),
            ));
        }
        let geometry_points = self
            .rules
            .iter()
            .filter_map(|rule| rule.geometry.as_ref())
            .map(|geometry| geometry.points.len())
            .fold(0usize, usize::saturating_add);
        if geometry_points > crate::trip::MAX_ROUTE_OVERLAY_POINTS {
            return Err(invalid(None, "too many geometry points"));
        }
        for (index, rule) in self.rules.iter().enumerate() {
            rule.validate(index)?;
        }
        Ok(())
    }

    /// Whether any rule holds only in time bands (so a request needs a time).
    pub fn has_time_bands(&self) -> bool {
        self.rules.iter().any(|rule| !rule.times.is_empty())
    }
}

fn check_string(rule: Option<usize>, value: &str) -> Result<(), TrafficSpeedsError> {
    if value.is_empty() || value.len() > MAX_STRING_BYTES || value.chars().any(char::is_control) {
        return Err(invalid(
            rule,
            format!("strings must be 1 to {MAX_STRING_BYTES} bytes without control characters"),
        ));
    }
    Ok(())
}

impl TrafficSpeedRule {
    /// A rule setting `speed_kph` on the edges its selectors (still to set)
    /// pick.
    pub fn speed(speed_kph: f64) -> Self {
        Self {
            speed_kph: Some(speed_kph),
            ..Self::default()
        }
    }

    /// A rule scaling the profile's own speed by `factor`.
    pub fn factor(factor: f64) -> Self {
        Self {
            factor: Some(factor),
            ..Self::default()
        }
    }

    /// This rule on road class `road_class` too.
    pub fn with_road_class(mut self, road_class: RoadType) -> Self {
        self.road_classes.push(road_class);
        self
    }

    /// This rule holding in `band` too.
    pub fn with_time_band(mut self, band: TrafficTimeBand) -> Self {
        self.times.push(band);
        self
    }

    fn has_selector(&self) -> bool {
        !self.road_classes.is_empty()
            || !self.highways.is_empty()
            || self.geometry.is_some()
            || !self.edge_ids.is_empty()
            || !self.osm_way_ids.is_empty()
    }

    fn validate(&self, index: usize) -> Result<(), TrafficSpeedsError> {
        let rule = Some(index);
        if let Some(id) = &self.id {
            check_string(rule, id)?;
        }
        for highway in &self.highways {
            check_string(rule, highway)?;
        }
        if !self.has_selector() {
            return Err(invalid(
                rule,
                "a rule needs a selector (roadClasses, highways, geometry, edgeIds or osmWayIds)",
            ));
        }
        match (self.speed_kph, self.factor) {
            (Some(speed), None) => {
                if !(speed.is_finite() && speed > 0.0 && speed <= MAX_ROUTE_OVERLAY_SPEED_KPH) {
                    return Err(invalid(
                        rule,
                        format!(
                            "speedKph must be above 0 and at most {MAX_ROUTE_OVERLAY_SPEED_KPH}"
                        ),
                    ));
                }
            }
            (None, Some(factor)) => {
                if !(factor.is_finite() && factor > 0.0 && factor <= MAX_TRAFFIC_SPEED_FACTOR) {
                    return Err(invalid(
                        rule,
                        format!("factor must be above 0 and at most {MAX_TRAFFIC_SPEED_FACTOR}"),
                    ));
                }
            }
            _ => {
                return Err(invalid(
                    rule,
                    "a rule needs exactly one of speedKph and factor",
                ));
            }
        }
        if let Some(geometry) = &self.geometry {
            let minimum = match geometry.kind {
                RouteOverlayGeometryKind::Point => 1,
                RouteOverlayGeometryKind::Line => 2,
                RouteOverlayGeometryKind::Polygon => 3,
            };
            if geometry.points.len() < minimum
                || geometry.points.iter().copied().any(invalid_point)
                || geometry.projection_distance_m == 0
                || geometry.projection_distance_m > MAX_ROUTE_PROJECTION_DISTANCE_M
            {
                return Err(invalid(rule, "invalid geometry"));
            }
        }
        if self.times.len() > MAX_TRAFFIC_SPEED_BANDS {
            return Err(invalid(
                rule,
                format!("more than {MAX_TRAFFIC_SPEED_BANDS} time bands"),
            ));
        }
        for band in &self.times {
            Band::parse(band).map_err(|reason| invalid(rule, reason))?;
        }
        Ok(())
    }
}

/// The motor vehicle profiles a rule without `profiles` applies to.
#[allow(deprecated)]
const DEFAULT_PROFILES: [MobilityProfile; 5] = [
    MobilityProfile::Default,
    MobilityProfile::Wheeled,
    MobilityProfile::Tracked,
    MobilityProfile::Emergency,
    MobilityProfile::Truck,
];

/// A parsed time band: the weekdays it starts on (bit 0 Monday) and its
/// minutes of the day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Band {
    days: u8,
    start: u32,
    end: u32,
}

const MINUTES_PER_DAY: u32 = 24 * 60;
const MS_PER_DAY: i64 = 86_400_000;

impl Band {
    fn parse(band: &TrafficTimeBand) -> Result<Self, String> {
        let days = match band.days.as_deref() {
            None => 0x7f,
            Some(days) => parse_days(days)?,
        };
        let start = parse_minutes(&band.start)
            .filter(|minutes| *minutes < MINUTES_PER_DAY)
            .ok_or_else(|| format!("start {:?} is not HH:MM from 00:00 to 23:59", band.start))?;
        let end = parse_minutes(&band.end)
            .ok_or_else(|| format!("end {:?} is not HH:MM from 00:00 to 24:00", band.end))?;
        if end == start {
            return Err("a band's end must differ from its start".to_string());
        }
        Ok(Self { days, start, end })
    }

    /// Whether the band holds at `minute` of the day on `weekday` (0 is
    /// Monday).
    fn holds(&self, weekday: u32, minute: u32) -> bool {
        let starts_on = |day: u32| self.days & (1 << day) != 0;
        if self.start < self.end {
            starts_on(weekday) && self.start <= minute && minute < self.end
        } else {
            // Past midnight: the evening of a day it starts on, or the
            // morning after one.
            (starts_on(weekday) && minute >= self.start)
                || (starts_on((weekday + 6) % 7) && minute < self.end)
        }
    }
}

/// `Mo-Fr`, `Sa,Su`, `Mo,We-Fr`, `Fr-Mo` as a weekday mask (bit 0 Monday).
fn parse_days(text: &str) -> Result<u8, String> {
    let day = |name: &str| {
        ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
            .iter()
            .position(|day| day.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("unknown weekday {name:?} (Mo, Tu, We, Th, Fr, Sa, Su)"))
    };
    let mut mask = 0u8;
    for part in text.split(',').map(str::trim) {
        if part.is_empty() {
            return Err(format!("days {text:?} has an empty part"));
        }
        let (first, last) = match part.split_once('-') {
            Some((first, last)) => (day(first)?, day(last)?),
            None => (day(part)?, day(part)?),
        };
        let mut current = first;
        loop {
            mask |= 1 << current;
            if current == last {
                break;
            }
            current = (current + 1) % 7;
        }
    }
    Ok(mask)
}

/// `HH:MM` as minutes of the day (`24:00` is 1440).
fn parse_minutes(text: &str) -> Option<u32> {
    let (hour, minute) = text.trim().split_once(':')?;
    if hour.is_empty() || hour.len() > 2 || minute.len() != 2 {
        return None;
    }
    let hour = hour.parse::<u32>().ok()?;
    let minute = minute.parse::<u32>().ok()?;
    ((hour < 24 && minute < 60) || (hour, minute) == (24, 0)).then_some(hour * 60 + minute)
}

/// The weekday (0 is Monday) and minute of the day of local time `local_ms`
/// (milliseconds since the epoch, on the local clock).
fn local_weekday_minute(local_ms: i64) -> (u32, u32) {
    let days = local_ms.div_euclid(MS_PER_DAY);
    // 1970-01-01 was a Thursday.
    let weekday = (days + 3).rem_euclid(7) as u32;
    let minute = (local_ms.rem_euclid(MS_PER_DAY) / 60_000) as u32;
    (weekday, minute)
}

/// What a rule sets.
#[derive(Debug, Clone, Copy, PartialEq)]
enum RuleSpeed {
    Kph(f64),
    Factor(f64),
}

#[derive(Debug, Clone)]
struct BoundRule {
    /// The compact edges the rule selects, ascending.
    edges: Vec<u32>,
    speed: RuleSpeed,
    profiles: Vec<MobilityProfile>,
    bands: Vec<Band>,
}

impl BoundRule {
    fn applies_to(&self, profile: MobilityProfile) -> bool {
        if self.profiles.is_empty() {
            DEFAULT_PROFILES.contains(&profile)
        } else {
            self.profiles.contains(&profile)
        }
    }

    fn holds_at(&self, weekday: u32, minute: u32) -> bool {
        self.bands.is_empty() || self.bands.iter().any(|band| band.holds(weekday, minute))
    }
}

/// What binding a document found, rule by rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrafficSpeedsReport {
    pub rules: Vec<TrafficRuleReport>,
    /// Distinct edges any rule selects.
    pub edge_count: usize,
}

impl TrafficSpeedsReport {
    /// Whether every selector resolved and every rule selects an edge.
    pub fn is_complete(&self) -> bool {
        self.rules.iter().all(TrafficRuleReport::is_complete)
    }
}

/// One rule's binding (see [`TrafficSpeedsReport`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrafficRuleReport {
    /// The rule's index in the document.
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Edges the rule selects.
    pub edge_count: usize,
    /// Edge ids the package does not hold, or every edge id when the
    /// document's `datasetHash` names another package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_edge_ids: Vec<u64>,
    /// OSM way ids no edge of the package lies on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved_osm_way_ids: Vec<i64>,
    /// Whether the rule's edge ids were dropped because the document's
    /// `datasetHash` is not the package's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dataset_mismatch: bool,
}

impl TrafficRuleReport {
    /// Whether every selector resolved and the rule selects an edge.
    pub fn is_complete(&self) -> bool {
        self.edge_count > 0
            && self.unresolved_edge_ids.is_empty()
            && self.unresolved_osm_way_ids.is_empty()
            && !self.dataset_mismatch
    }
}

/// A traffic speeds document bound to one package
/// ([`RoutingEngine::bind_traffic_speeds`]): every rule's edges resolved, so
/// requests on that package evaluate it without projecting anything.
#[derive(Debug, Clone)]
pub struct BoundTrafficSpeeds {
    document: Arc<TrafficSpeeds>,
    /// The content hash of the package it was bound to.
    package_hash: String,
    time_zone: PosixTimeZone,
    rules: Vec<BoundRule>,
    report: TrafficSpeedsReport,
}

impl BoundTrafficSpeeds {
    /// The document it was bound from.
    pub fn document(&self) -> &TrafficSpeeds {
        &self.document
    }

    /// What binding found: each rule's edge count and unresolved selectors.
    pub fn report(&self) -> &TrafficSpeedsReport {
        &self.report
    }

    /// The content hash of the package it was bound to.
    pub fn package_hash(&self) -> &str {
        &self.package_hash
    }

    /// The indexes of the rules that hold at `utc_ms` (in the package's
    /// local time) for `profile`.
    pub fn active_rules(&self, utc_ms: Option<i64>, profile: MobilityProfile) -> Vec<usize> {
        self.active_rules_in(utc_ms, None, profile)
    }

    /// [`Self::active_rules`] in the local time `utc_offset_s` seconds east
    /// of UTC, as a request with that `RouteOptions::utc_offset_s` reads
    /// them; `None`: the package's.
    pub fn active_rules_in(
        &self,
        utc_ms: Option<i64>,
        utc_offset_s: Option<i32>,
        profile: MobilityProfile,
    ) -> Vec<usize> {
        let local = utc_ms.map(|utc_ms| {
            let offset_s = utc_offset_s.unwrap_or_else(|| self.time_zone.utc_offset_s(utc_ms));
            local_weekday_minute(utc_ms.saturating_add(i64::from(offset_s) * 1000))
        });
        self.rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.applies_to(profile))
            .filter(|(_, rule)| match local {
                Some((weekday, minute)) => rule.holds_at(weekday, minute),
                None => rule.bands.is_empty(),
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// The speeds (km/h) the rules set at the options' evaluation time for
    /// `profile`, by edge id. Factors scale the profile's speed under the
    /// options' costing (conditional speed limits at that time included).
    fn speeds(
        &self,
        engine: &RoutingEngine,
        profile: MobilityProfile,
        options: &RouteOptions,
    ) -> Result<BTreeMap<u64, f64>, RouteError> {
        let at = options.costing.conditional_restriction_eval_at_ms;
        if at.is_none() && self.rules.iter().any(|rule| !rule.bands.is_empty()) {
            return Err(RouteError::InvalidRequest {
                reason: "traffic speeds with time bands need departureAtMs",
            });
        }
        let active = self.active_rules_in(at, options.utc_offset_s, profile);
        let mut by_edge = FxHashMap::<u32, RuleSpeed>::default();
        for index in active {
            let rule = &self.rules[index];
            for edge in &rule.edges {
                // The last active rule on an edge sets it.
                by_edge.insert(*edge, rule.speed);
            }
        }
        if by_edge.is_empty() {
            return Ok(BTreeMap::new());
        }
        let graph = engine.package().view();
        // The profile's own speeds: the request's costing, without any of
        // its speed or cost adjustments.
        let free_flow_options = RouteOptions {
            costing: options.costing,
            sar: options.sar.clone(),
            opened_edge_ids: options.opened_edge_ids.clone(),
            ..RouteOptions::default()
        };
        let policy = CostingPolicy::new(profile, &free_flow_options);
        let profile_bit = graph.profile_bit(profile);
        let mode_mask = profile.mobility_mode_mask();
        let mut speeds = BTreeMap::new();
        for (edge, speed) in by_edge {
            let kph = match speed {
                RuleSpeed::Kph(kph) => kph,
                RuleSpeed::Factor(factor) => {
                    let EdgeCostDecision::Allowed(costed) =
                        graph.edge_cost_decision(&policy, edge, profile_bit, mode_mask)
                    else {
                        continue;
                    };
                    let (distance_m, duration_s) = (
                        costed.breakdown.base_distance_cost,
                        costed.breakdown.speed_time_s,
                    );
                    if !(distance_m > 0.0 && duration_s > 0.0 && duration_s.is_finite()) {
                        continue;
                    }
                    (factor * distance_m / duration_s * 3.6).min(MAX_ROUTE_OVERLAY_SPEED_KPH)
                }
            };
            if kph.is_finite() && kph > 0.0 {
                speeds.insert(graph.edge_id(edge as usize), kph);
            }
        }
        Ok(speeds)
    }
}

/// Traffic speeds on a request: a document, bound to the engine's package
/// per request, or one already bound ([`BoundTrafficSpeeds`]), reused
/// across requests. Its JSON form is the document; reading it validates it.
#[derive(Clone)]
pub struct TrafficSpeedsRef(Source);

#[derive(Clone)]
enum Source {
    Document(Arc<TrafficSpeeds>),
    Bound(Arc<BoundTrafficSpeeds>),
}

impl TrafficSpeedsRef {
    /// The document, bound or not.
    pub fn document(&self) -> &TrafficSpeeds {
        match &self.0 {
            Source::Document(document) => document,
            Source::Bound(bound) => bound.document(),
        }
    }

    /// The bound document, when it is one.
    pub fn bound(&self) -> Option<&Arc<BoundTrafficSpeeds>> {
        match &self.0 {
            Source::Bound(bound) => Some(bound),
            Source::Document(_) => None,
        }
    }

    /// The bound document on `engine`'s package: this one when bound to it,
    /// else bound now. A document bound to another package is refused.
    pub(crate) fn bind(
        &self,
        engine: &RoutingEngine,
    ) -> Result<Arc<BoundTrafficSpeeds>, RouteError> {
        match &self.0 {
            Source::Bound(bound) => {
                if bound.package_hash != engine.package().content_hash() {
                    return Err(RouteError::InvalidRequest {
                        reason: "traffic speeds bound to another package",
                    });
                }
                Ok(bound.clone())
            }
            Source::Document(document) => engine
                .bind_traffic_speeds_shared(document.clone())
                .map(Arc::new)
                .map_err(|_| RouteError::InvalidRequest {
                    reason: "traffic speeds",
                }),
        }
    }
}

impl From<TrafficSpeeds> for TrafficSpeedsRef {
    fn from(document: TrafficSpeeds) -> Self {
        Self(Source::Document(Arc::new(document)))
    }
}

impl From<BoundTrafficSpeeds> for TrafficSpeedsRef {
    fn from(bound: BoundTrafficSpeeds) -> Self {
        Self(Source::Bound(Arc::new(bound)))
    }
}

impl From<Arc<BoundTrafficSpeeds>> for TrafficSpeedsRef {
    fn from(bound: Arc<BoundTrafficSpeeds>) -> Self {
        Self(Source::Bound(bound))
    }
}

impl std::fmt::Debug for TrafficSpeedsRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Source::Document(document) => f.debug_tuple("Document").field(document).finish(),
            Source::Bound(bound) => f
                .debug_struct("Bound")
                .field("package_hash", &bound.package_hash)
                .field("document", &bound.document)
                .finish(),
        }
    }
}

/// Two references are equal when their documents are.
impl PartialEq for TrafficSpeedsRef {
    fn eq(&self, other: &Self) -> bool {
        self.document() == other.document()
    }
}

impl Serialize for TrafficSpeedsRef {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.document().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TrafficSpeedsRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let document = TrafficSpeeds::deserialize(deserializer)?;
        document.validate().map_err(serde::de::Error::custom)?;
        Ok(document.into())
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for TrafficSpeedsRef {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        TrafficSpeeds::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        TrafficSpeeds::schema_id()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        TrafficSpeeds::json_schema(generator)
    }
}

impl RoutingEngine {
    /// Binds `speeds` to this engine's package (see the
    /// [module docs](crate::traffic)): validates it, resolves every rule's
    /// selectors to edges once, and reports what did not resolve (an edge
    /// id the package does not hold, an OSM way no edge lies on, a rule
    /// that selects nothing). Requests on this package that carry the
    /// result ([`TrafficSpeedsRef`]) evaluate it without projecting
    /// anything.
    pub fn bind_traffic_speeds(
        &self,
        speeds: TrafficSpeeds,
    ) -> Result<BoundTrafficSpeeds, TrafficSpeedsError> {
        self.bind_traffic_speeds_shared(Arc::new(speeds))
    }

    fn bind_traffic_speeds_shared(
        &self,
        document: Arc<TrafficSpeeds>,
    ) -> Result<BoundTrafficSpeeds, TrafficSpeedsError> {
        document.validate()?;
        let package = self.package();
        let graph = package.view();
        let request = self.route_graph_view().request();
        let edge_count = graph.edge_count;
        let edge_ids_apply = document
            .dataset_hash
            .as_deref()
            .is_none_or(|hash| hash.eq_ignore_ascii_case(package.dataset_hash()));
        // The edges of each OSM way a rule names.
        let wanted_ways = document
            .rules
            .iter()
            .flat_map(|rule| rule.osm_way_ids.iter().copied())
            .collect::<FxHashSet<_>>();
        let mut way_edges = FxHashMap::<i64, Vec<u32>>::default();
        if !wanted_ways.is_empty() {
            for edge in 0..edge_count as u32 {
                let way = graph
                    .si_way
                    .get(graph.edge_shared_info[edge as usize] as usize);
                if way != 0 && wanted_ways.contains(&way) {
                    way_edges.entry(way).or_default().push(edge);
                }
            }
        }
        // `highway` values, per attribute class.
        let mut highway_of_class = FxHashMap::<u32, Option<Arc<str>>>::default();
        let mut highway = |edge: u32| -> Option<Arc<str>> {
            let shared = graph.edge_shared_info[edge as usize] as usize;
            let class = graph.si_attr_class.get(shared).copied()?;
            highway_of_class
                .entry(class)
                .or_insert_with(|| {
                    request
                        .class_leg_info(class as usize)
                        .and_then(|info| info.highway)
                })
                .clone()
        };
        let mut rules = Vec::with_capacity(document.rules.len());
        let mut report = TrafficSpeedsReport::default();
        let mut selected = FxHashSet::<u32>::default();
        for (index, rule) in document.rules.iter().enumerate() {
            let mut rule_report = TrafficRuleReport {
                index,
                id: rule.id.clone(),
                ..TrafficRuleReport::default()
            };
            // Each selector's edges, the most selective first.
            let mut sets = Vec::<FxHashSet<u32>>::new();
            if !rule.edge_ids.is_empty() {
                let mut edges = FxHashSet::default();
                if edge_ids_apply {
                    for edge_id in &rule.edge_ids {
                        match graph.edge_for_id(*edge_id) {
                            Some(edge) => {
                                edges.insert(edge);
                            }
                            None => rule_report.unresolved_edge_ids.push(*edge_id),
                        }
                    }
                } else {
                    rule_report.dataset_mismatch = true;
                    rule_report.unresolved_edge_ids = rule.edge_ids.clone();
                }
                sets.push(edges);
            }
            if !rule.osm_way_ids.is_empty() {
                let mut edges = FxHashSet::default();
                for way in &rule.osm_way_ids {
                    match way_edges.get(way) {
                        Some(found) => edges.extend(found),
                        None => rule_report.unresolved_osm_way_ids.push(*way),
                    }
                }
                sets.push(edges);
            }
            if let Some(geometry) = &rule.geometry {
                let projection = project_route_overlay_geometry(
                    self.route_graph_view(),
                    geometry.kind,
                    &geometry.points,
                    geometry.projection_distance_m,
                );
                sets.push(
                    projection
                        .edge_ids
                        .iter()
                        .filter_map(|edge_id| graph.edge_for_id(*edge_id))
                        .collect(),
                );
            }
            sets.sort_by_key(FxHashSet::len);
            rule_report.unresolved_edge_ids.sort_unstable();
            rule_report.unresolved_edge_ids.dedup();
            rule_report.unresolved_osm_way_ids.sort_unstable();
            rule_report.unresolved_osm_way_ids.dedup();
            let road_classes = &rule.road_classes;
            let mut keep = |edge: u32| {
                let index = edge as usize;
                if !road_classes.is_empty()
                    && !road_type_from_rank(graph.edge_road_rank(index))
                        .is_some_and(|road_type| road_classes.contains(&road_type))
                {
                    return false;
                }
                let reversed = graph.edge_flags(index) & EDGE_FLAG_SHAPE_REVERSED != 0;
                match rule.direction {
                    TrafficDirection::Both => {}
                    TrafficDirection::Forward if reversed => return false,
                    TrafficDirection::Backward if !reversed => return false,
                    _ => {}
                }
                if !rule.highways.is_empty()
                    && !highway(edge).is_some_and(|value| {
                        rule.highways
                            .iter()
                            .any(|wanted| wanted.as_str() == &*value)
                    })
                {
                    return false;
                }
                sets.iter().all(|set| set.contains(&edge))
            };
            let mut edges = match sets.first() {
                Some(first) => first.iter().copied().filter(|edge| keep(*edge)).collect(),
                None => (0..edge_count as u32)
                    .filter(|edge| keep(*edge))
                    .collect::<Vec<_>>(),
            };
            edges.sort_unstable();
            rule_report.edge_count = edges.len();
            selected.extend(&edges);
            report.rules.push(rule_report);
            let bands = rule
                .times
                .iter()
                .map(|band| Band::parse(band).map_err(|reason| invalid(Some(index), reason)))
                .collect::<Result<Vec<_>, _>>()?;
            rules.push(BoundRule {
                edges,
                speed: match (rule.speed_kph, rule.factor) {
                    (Some(kph), _) => RuleSpeed::Kph(kph),
                    (None, Some(factor)) => RuleSpeed::Factor(factor),
                    (None, None) => unreachable!("validated"),
                },
                profiles: rule.profiles.clone(),
                bands,
            });
        }
        report.edge_count = selected.len();
        Ok(BoundTrafficSpeeds {
            document,
            package_hash: package.content_hash().to_string(),
            time_zone: self.time_zone().unwrap_or(PosixTimeZone::UTC),
            rules,
            report,
        })
    }
}

/// Applies a request's traffic speeds to its options: the speeds of the
/// rules active at the options' evaluation time (set by
/// `time::resolve_evaluation_time` before) join `edge_speed_overrides`,
/// the slower speed standing where one is already set. The speeds are not
/// counted against the request's edge constraint limit, which bounds what
/// the request itself names; the document is bounded by its own limits.
pub(crate) fn apply_traffic_speeds(
    engine: &RoutingEngine,
    traffic: Option<&TrafficSpeedsRef>,
    profile: MobilityProfile,
    options: &mut RouteOptions,
) -> Result<(), RouteError> {
    let Some(traffic) = traffic else {
        return Ok(());
    };
    let bound = traffic.bind(engine)?;
    for (edge_id, speed_kph) in bound.speeds(engine, profile, options)? {
        options
            .edge_speed_overrides
            .entry(edge_id)
            .and_modify(|current| *current = current.min(speed_kph))
            .or_insert(speed_kph);
    }
    Ok(())
}

macro_rules! with_traffic_speeds {
    ($($request:ty),*) => {$(
        impl $request {
            /// This request with traffic speeds (see [`crate::traffic`]): a
            /// [`TrafficSpeeds`] document, or one bound to the package
            /// ([`BoundTrafficSpeeds`]), evaluated at the request's
            /// `departure_at_ms`.
            #[must_use]
            pub fn with_traffic_speeds(mut self, speeds: impl Into<TrafficSpeedsRef>) -> Self {
                self.traffic_speeds = Some(speeds.into());
                self
            }
        }
    )*};
}

with_traffic_speeds!(
    crate::RouteRequest,
    crate::RouteMatrixRequest,
    crate::RouteIsochroneRequest,
    crate::RouteAreaIsochroneRequest,
    crate::NearestRequest,
    crate::OptimizeTripRequest
);
