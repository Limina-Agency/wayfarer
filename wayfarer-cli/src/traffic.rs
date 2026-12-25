//! `--speeds FILE` and `--depart-at TIME` on the query commands: traffic
//! speeds (`wayfarer::traffic`), bound to the package once, and the time a
//! request is evaluated at.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, NaiveDateTime};
use clap::Args;
use wayfarer::{
    BoundTrafficSpeeds, MobilityProfile, RouteOptions, RoutingEngine, TrafficSpeeds,
    TrafficSpeedsRef,
};

use crate::Failure;
use crate::query::read_text;

/// Traffic speeds and the departure time of a query.
#[derive(Debug, Clone, Default, Args)]
pub(crate) struct TrafficArgs {
    /// Traffic speeds: a JSON document or a CSV of rules (by extension,
    /// else by content; see docs/time-of-day.md), evaluated at the
    /// departure time. Overrides a request's `trafficSpeeds`.
    #[arg(long = "speeds", value_name = "FILE")]
    pub(crate) speeds: Option<PathBuf>,
    /// When the trip departs, ISO 8601: local time in the package's time
    /// zone (`2026-12-08T08:00`) or with an offset (`2026-12-08T07:00Z`,
    /// `…+01:00`). Time bands of `--speeds`, overlay windows and
    /// conditional restrictions are evaluated at it. Overrides a request's
    /// `departureAtMs`.
    #[arg(long, value_name = "TIME", value_parser = parse_depart_at)]
    pub(crate) depart_at: Option<DepartAt>,
    /// The local time to use instead of the package's time zone, as an
    /// offset from UTC (`+02:00`, `-05:00`, `Z`): for the other time zone
    /// of a package that spans two. `--depart-at` without an offset, time
    /// bands and conditional restrictions are read in it. Overrides a
    /// request's `options.utcOffsetS`.
    #[arg(long, value_name = "OFFSET", value_parser = parse_utc_offset, allow_hyphen_values = true)]
    pub(crate) utc_offset: Option<i32>,
}

/// A `--depart-at` time: an instant, or a wall-clock time in the package's
/// zone (milliseconds since the epoch on the local clock).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DepartAt {
    Utc(i64),
    Local(i64),
}

impl DepartAt {
    /// The time in UTC: a wall-clock time is in the local time
    /// `utc_offset_s` from UTC, or in the package's zone without one.
    pub(crate) fn utc_ms(self, engine: &RoutingEngine, utc_offset_s: Option<i32>) -> i64 {
        match (self, utc_offset_s) {
            (Self::Utc(ms), _) => ms,
            (Self::Local(local_ms), Some(offset_s)) => {
                local_ms.saturating_sub(i64::from(offset_s) * 1000)
            }
            (Self::Local(local_ms), None) => engine.utc_ms_from_local_ms(local_ms),
        }
    }
}

/// An offset from UTC in seconds: `Z` or `±HH:MM` (`±HH` and `±HHMM` too).
fn parse_utc_offset(text: &str) -> Result<i32, String> {
    let error = || format!("`{text}` is not an offset from UTC (+02:00, -05:30 or Z)");
    if matches!(text, "Z" | "z") {
        return Ok(0);
    }
    let (sign, digits) = match text.split_at_checked(1) {
        Some(("+", digits)) => (1, digits),
        Some(("-", digits)) => (-1, digits),
        _ => return Err(error()),
    };
    let (hours, minutes) = match digits.split_once(':') {
        Some((hours, minutes)) if minutes.len() == 2 => (hours, minutes),
        None if digits.len() == 4 && digits.is_ascii() => digits.split_at(2),
        None => (digits, "00"),
        _ => return Err(error()),
    };
    if hours.len() != 2
        || !hours
            .bytes()
            .chain(minutes.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(error());
    }
    let hours = hours.parse::<i32>().map_err(|_| error())?;
    let minutes = minutes.parse::<i32>().map_err(|_| error())?;
    if hours > 23 || minutes > 59 {
        return Err(error());
    }
    Ok(sign * (hours * 3_600 + minutes * 60))
}

/// ISO 8601 with `T` or a space, minutes or seconds (with a fraction), and
/// an optional `Z` or `±HH:MM` offset.
pub(crate) fn parse_depart_at(text: &str) -> Result<DepartAt, String> {
    let spaced = text.trim().replacen(' ', "T", 1);
    let error = || {
        format!(
            "`{text}` is not an ISO 8601 time (2026-12-08T08:00 local, or with Z or an offset \
             such as +01:00)"
        )
    };
    let has_zone = spaced.ends_with(['Z', 'z'])
        || spaced
            .rsplit_once('T')
            .is_some_and(|(_, time)| time.contains(['+', '-']));
    if has_zone {
        for format in [
            "%Y-%m-%dT%H:%M:%S%.f%:z",
            "%Y-%m-%dT%H:%M%:z",
            "%Y-%m-%dT%H:%M:%S%.f%z",
            "%Y-%m-%dT%H:%M%z",
        ] {
            let zoned = if spaced.ends_with(['Z', 'z']) {
                format!("{}+00:00", &spaced[..spaced.len() - 1])
            } else {
                spaced.clone()
            };
            if let Ok(time) = DateTime::parse_from_str(&zoned, format) {
                return Ok(DepartAt::Utc(time.timestamp_millis()));
            }
        }
        return Err(error());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(time) = NaiveDateTime::parse_from_str(&spaced, format) {
            return Ok(DepartAt::Local(time.and_utc().timestamp_millis()));
        }
    }
    Err(error())
}

/// What the flags resolved to on one package.
#[derive(Debug, Clone, Default)]
pub(crate) struct Traffic {
    depart_at: Option<DepartAt>,
    utc_offset_s: Option<i32>,
    speeds: Option<Arc<BoundTrafficSpeeds>>,
    /// Whether the active rules were noted already (a batch notes once).
    noted: std::cell::Cell<bool>,
}

impl TrafficArgs {
    /// Reads and binds `--speeds` (reporting unresolved selectors on
    /// stderr).
    pub(crate) fn resolve(&self, engine: &RoutingEngine) -> Result<Traffic, Failure> {
        let speeds = match &self.speeds {
            None => None,
            Some(path) => {
                let document = read_speeds(path)?;
                let bound = engine
                    .bind_traffic_speeds(document)
                    .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
                report_binding(path, &bound);
                Some(Arc::new(bound))
            }
        };
        Ok(Traffic {
            depart_at: self.depart_at,
            utc_offset_s: self.utc_offset,
            speeds,
            noted: std::cell::Cell::new(false),
        })
    }
}

impl Traffic {
    /// Sets a request's departure, UTC offset and traffic speeds from the
    /// flags (a flag overrides the request's own), and notes on stderr which rules hold
    /// at the departure for `profile`.
    pub(crate) fn apply(
        &self,
        engine: &RoutingEngine,
        profile: MobilityProfile,
        options: &mut RouteOptions,
        departure_at_ms: &mut Option<i64>,
        traffic_speeds: &mut Option<TrafficSpeedsRef>,
    ) {
        if self.utc_offset_s.is_some() {
            options.utc_offset_s = self.utc_offset_s;
        }
        if let Some(at) = self.depart_at {
            *departure_at_ms = Some(at.utc_ms(engine, options.utc_offset_s));
        }
        if let Some(bound) = &self.speeds {
            *traffic_speeds = Some(TrafficSpeedsRef::from(bound.clone()));
            if self.noted.replace(true) {
                return;
            }
            let active = bound.active_rules_in(*departure_at_ms, options.utc_offset_s, profile);
            let rules = bound.document().rules.len();
            let names = active
                .iter()
                .map(|index| rule_name(bound.document(), *index))
                .collect::<Vec<_>>()
                .join(", ");
            match departure_at_ms {
                Some(_) => eprintln!(
                    "traffic speeds: {} of {rules} rules hold at the departure for {}{}",
                    active.len(),
                    profile_name(profile),
                    if names.is_empty() {
                        String::new()
                    } else {
                        format!(" ({names})")
                    }
                ),
                None if bound.document().has_time_bands() => eprintln!(
                    "warning: traffic speeds with time bands need a departure time (--depart-at)"
                ),
                None => {}
            }
        }
    }
}

/// A rule's id, or its index.
fn rule_name(document: &TrafficSpeeds, index: usize) -> String {
    document.rules[index]
        .id
        .clone()
        .unwrap_or_else(|| format!("rule {index}"))
}

fn profile_name(profile: MobilityProfile) -> String {
    serde_json::to_value(profile)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{profile:?}"))
}

/// The document in `path`: CSV for a `.csv` file, JSON for `.json`, else
/// JSON when it starts with `{`.
fn read_speeds(path: &Path) -> Result<TrafficSpeeds, Failure> {
    let text = read_text(path)?;
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let csv = match extension.as_deref() {
        Some("csv") => true,
        Some("json") => false,
        _ => !text.trim_start().starts_with('{'),
    };
    if csv {
        TrafficSpeeds::from_csv(&text)
    } else {
        TrafficSpeeds::from_json(&text)
    }
    .map_err(|error| Failure::new(format!("{}: {error}", path.display())))
}

/// One line on stderr for the binding, and one per rule that did not fully
/// resolve.
fn report_binding(path: &Path, bound: &BoundTrafficSpeeds) {
    let report = bound.report();
    eprintln!(
        "traffic speeds: {} rules on {} edges ({})",
        report.rules.len(),
        report.edge_count,
        path.display()
    );
    for rule in report.rules.iter().filter(|rule| !rule.is_complete()) {
        let name = rule_name(bound.document(), rule.index);
        let mut problems = Vec::new();
        if rule.dataset_mismatch {
            problems.push("its edge ids name another package (datasetHash)".to_string());
        } else if !rule.unresolved_edge_ids.is_empty() {
            problems.push(format!(
                "{} edge ids not in the package ({})",
                rule.unresolved_edge_ids.len(),
                sample(&rule.unresolved_edge_ids)
            ));
        }
        if !rule.unresolved_osm_way_ids.is_empty() {
            problems.push(format!(
                "{} OSM ways not in the package ({})",
                rule.unresolved_osm_way_ids.len(),
                sample(&rule.unresolved_osm_way_ids)
            ));
        }
        if rule.edge_count == 0 {
            problems.push("selects no edge".to_string());
        }
        eprintln!("warning: traffic speeds, {name}: {}", problems.join("; "));
    }
}

/// The first few values, comma-separated.
fn sample<T: std::fmt::Display>(values: &[T]) -> String {
    let mut text = values
        .iter()
        .take(5)
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if values.len() > 5 {
        text.push_str(", …");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_offsets_parse() {
        assert_eq!(parse_utc_offset("+02:00"), Ok(7_200));
        assert_eq!(parse_utc_offset("-05:30"), Ok(-19_800));
        assert_eq!(parse_utc_offset("+0545"), Ok(20_700));
        assert_eq!(parse_utc_offset("-03"), Ok(-10_800));
        assert_eq!(parse_utc_offset("Z"), Ok(0));
        for bad in [
            "", "2", "02:00", "+2", "+2:00", "+24:00", "+02:60", "+02:0", "+-1:00", "+é1", "CET",
        ] {
            assert!(parse_utc_offset(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn departure_times_parse_as_local_or_zoned() {
        let local = chrono::NaiveDate::from_ymd_opt(2026, 12, 8)
            .unwrap()
            .and_hms_opt(8, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        assert_eq!(
            parse_depart_at("2026-12-08T08:00"),
            Ok(DepartAt::Local(local))
        );
        assert_eq!(
            parse_depart_at("2026-12-08 08:00:00"),
            Ok(DepartAt::Local(local))
        );
        assert_eq!(
            parse_depart_at("2026-12-08T08:00:00.000"),
            Ok(DepartAt::Local(local))
        );
        let utc = local - 3_600_000;
        assert_eq!(parse_depart_at("2026-12-08T07:00Z"), Ok(DepartAt::Utc(utc)));
        assert_eq!(
            parse_depart_at("2026-12-08T07:00:00Z"),
            Ok(DepartAt::Utc(utc))
        );
        assert_eq!(
            parse_depart_at("2026-12-08T08:00+01:00"),
            Ok(DepartAt::Utc(utc))
        );
        assert_eq!(
            parse_depart_at("2026-12-08T02:00:00-05:00"),
            Ok(DepartAt::Utc(utc))
        );
        assert_eq!(
            parse_depart_at("2026-12-08T08:00:00+0100"),
            Ok(DepartAt::Utc(utc))
        );
        for bad in [
            "tomorrow",
            "2026-12-08",
            "08:00",
            "2026-13-01T08:00",
            "2026-12-08T08:00+1",
        ] {
            assert!(parse_depart_at(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn speeds_files_are_read_by_extension_or_content() {
        let dir = std::env::temp_dir().join(format!("wayfarer-speeds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("speeds.txt");
        std::fs::write(&csv, "road_class,factor\nprimary,0.5\n").unwrap();
        assert_eq!(read_speeds(&csv).unwrap().rules[0].factor, Some(0.5));
        let json = dir.join("speeds");
        std::fs::write(
            &json,
            r#"{"rules": [{"roadClasses": ["primary"], "speedKph": 20}]}"#,
        )
        .unwrap();
        assert_eq!(read_speeds(&json).unwrap().rules[0].speed_kph, Some(20.0));
        let broken = dir.join("broken.json");
        std::fs::write(&broken, r#"{"rules": [{"factor": 0.5}]}"#).unwrap();
        assert!(
            read_speeds(&broken)
                .unwrap_err()
                .message
                .contains("selector")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
