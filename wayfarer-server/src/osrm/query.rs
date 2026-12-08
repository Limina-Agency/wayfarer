//! Parsing OSRM v1 request URLs: the service, profile and coordinates of the
//! path, and the query options, with OSRM's error codes.

use wayfarer::{GeoPoint, MobilityProfile, RouteCostingOptions};

use super::OsrmError;
use super::geometry::{Geometries, decode_polyline};

/// An OSRM service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Route,
    Table,
    Nearest,
    Trip,
    Match,
}

impl Service {
    /// The service by its path segment; `InvalidService` for others
    /// (`tile` included).
    pub fn parse(name: &str) -> Result<Self, OsrmError> {
        Ok(match name {
            "route" => Self::Route,
            "table" => Self::Table,
            "nearest" => Self::Nearest,
            "trip" => Self::Trip,
            "match" => Self::Match,
            _ => {
                return Err(OsrmError::new(
                    "InvalidService",
                    format!(
                        "service `{name}` is not supported (route, table, nearest, trip, match)"
                    ),
                ));
            }
        })
    }

    /// Whether `name` names an OSRM service, supported or not.
    pub fn is_osrm_name(name: &str) -> bool {
        matches!(
            name,
            "route" | "table" | "nearest" | "trip" | "match" | "tile"
        )
    }
}

/// The Wayfarer profile for an OSRM profile name: OSRM's usual names
/// (`driving`/`car`, `walking`/`foot`, `cycling`/`bike`) or a Wayfarer
/// profile's own JSON name.
pub fn parse_profile(name: &str) -> Result<MobilityProfile, OsrmError> {
    let wayfarer = match name {
        "driving" | "car" => "wheeled",
        "walking" | "foot" => "on_foot",
        "cycling" | "bike" => "bicycle",
        other => other,
    };
    serde_json::from_value(serde_json::Value::String(wayfarer.to_string())).map_err(|_| {
        OsrmError::new(
            "InvalidUrl",
            format!(
                "unknown profile `{name}` (driving, car, walking, foot, cycling, bike, or a \
                 wayfarer profile: wheeled, on_foot, tracked, emergency, legged, bicycle, truck)"
            ),
        )
    })
}

/// The `mode` OSRM steps report for a profile.
pub fn travel_mode(profile: MobilityProfile) -> &'static str {
    match profile {
        MobilityProfile::OnFoot | MobilityProfile::Legged => "walking",
        MobilityProfile::Bicycle => "cycling",
        _ => "driving",
    }
}

/// The coordinates of the path's last segment: `lng,lat;lng,lat;...`,
/// `polyline(...)` or `polyline6(...)`, with an optional `.json` suffix.
pub fn parse_coordinates(text: &str) -> Result<Vec<GeoPoint>, OsrmError> {
    let text = match text.rsplit_once('.') {
        Some((rest, "json")) => rest,
        Some((_, "flatbuffers")) => {
            return Err(OsrmError::new(
                "InvalidOptions",
                "only the json format is supported",
            ));
        }
        _ => text,
    };
    let invalid = || OsrmError::new("InvalidUrl", format!("coordinates `{text}` do not parse"));
    let points = if let Some(encoded) = text
        .strip_prefix("polyline(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        decode_polyline(encoded, 5).ok_or_else(invalid)?
    } else if let Some(encoded) = text
        .strip_prefix("polyline6(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        decode_polyline(encoded, 6).ok_or_else(invalid)?
    } else {
        text.split(';')
            .map(|pair| {
                let (lng, lat) = pair.split_once(',').ok_or_else(invalid)?;
                let lng: f64 = lng.trim().parse().map_err(|_| invalid())?;
                let lat: f64 = lat.trim().parse().map_err(|_| invalid())?;
                if !lng.is_finite()
                    || !lat.is_finite()
                    || !(-180.0..=180.0).contains(&lng)
                    || !(-90.0..=90.0).contains(&lat)
                {
                    return Err(OsrmError::new(
                        "InvalidValue",
                        format!("coordinate `{pair}` is out of range"),
                    ));
                }
                Ok(GeoPoint::new(lat, lng))
            })
            .collect::<Result<_, _>>()?
    };
    if points.is_empty() {
        return Err(invalid());
    }
    Ok(points)
}

/// The `annotations=` a route, trip or match asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Annotations {
    pub distance: bool,
    pub duration: bool,
    pub speed: bool,
    pub weight: bool,
}

impl Annotations {
    pub fn any(self) -> bool {
        self.distance || self.duration || self.speed || self.weight
    }
}

/// The `overview=` of a route, trip or match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overview {
    #[default]
    Simplified,
    Full,
    False,
}

/// How a route, trip or match is written: the options they share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Output {
    pub steps: bool,
    pub geometries: Geometries,
    pub overview: Overview,
    pub annotations: Annotations,
}

/// The general options every service takes, one entry per coordinate where
/// OSRM has one.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct General {
    /// `bearings=`: `(value, range)` per coordinate.
    pub bearings: Vec<Option<(u16, u16)>>,
    /// `radiuses=`: metres per coordinate; `None` for an empty entry and
    /// `Some(None)` for `unlimited`.
    pub radiuses: Vec<Option<Option<f64>>>,
    /// `exclude=`: as costing avoidances.
    pub exclude: Vec<String>,
    /// `skip_waypoints=true`.
    pub skip_waypoints: bool,
}

impl General {
    /// The correlation radius for the whole request: the largest of the
    /// given radiuses (`unlimited` is the engine's maximum), or none for the
    /// engine's default.
    pub fn max_radius_m(&self) -> Option<u32> {
        let max = wayfarer::limits::MAX_CORRELATION_DISTANCE_M;
        self.radiuses
            .iter()
            .flatten()
            .map(|radius| radius.map_or(max, |metres| (metres.ceil() as u32).clamp(1, max)))
            .max()
    }

    /// `costing` with the excluded classes avoided as strongly as the engine
    /// allows (a soft avoidance, not a hard exclusion).
    pub fn apply_exclude(&self, costing: &mut RouteCostingOptions) {
        for class in &self.exclude {
            match class.as_str() {
                "toll" => costing.avoid_tolls = 1.0,
                "motorway" => costing.avoid_motorways = 1.0,
                "ferry" => costing.avoid_ferries = 1.0,
                _ => {}
            }
        }
    }
}

/// Parsed query options.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Options {
    pub general: General,
    pub output: Output,
    /// `alternatives=` (route): how many, at most 3.
    pub alternatives: usize,
    /// `sources=` / `destinations=` (table): indexes, none for all.
    pub sources: Option<Vec<usize>>,
    pub destinations: Option<Vec<usize>>,
    /// `annotations=` of a table: durations, distances.
    pub table_durations: bool,
    pub table_distances: bool,
    /// `fallback_speed=` (table), m/s.
    pub fallback_speed: Option<f64>,
    /// `fallback_coordinate=snapped` (table).
    pub fallback_snapped: bool,
    /// `scale_factor=` (table).
    pub scale_factor: Option<f64>,
    /// `number=` (nearest).
    pub number: usize,
    /// `roundtrip=`, `source=first`, `destination=last` (trip).
    pub roundtrip: bool,
    pub source_first: bool,
    pub destination_last: bool,
    /// `timestamps=` (match), UNIX seconds.
    pub timestamps: Option<Vec<i64>>,
    /// `gaps=ignore` (match).
    pub gaps_ignore: bool,
    /// What the response notes about options it accepted but ignored.
    pub ignored: Vec<&'static str>,
}

/// The query parameters each service accepts besides the general ones.
fn service_parameters(service: Service) -> &'static [&'static str] {
    match service {
        Service::Route => &[
            "alternatives",
            "steps",
            "annotations",
            "geometries",
            "overview",
            "continue_straight",
            "waypoints",
        ],
        Service::Table => &[
            "sources",
            "destinations",
            "annotations",
            "fallback_speed",
            "fallback_coordinate",
            "scale_factor",
        ],
        Service::Nearest => &["number"],
        Service::Trip => &[
            "roundtrip",
            "source",
            "destination",
            "steps",
            "annotations",
            "geometries",
            "overview",
        ],
        Service::Match => &[
            "steps",
            "geometries",
            "annotations",
            "overview",
            "timestamps",
            "gaps",
            "tidy",
            "waypoints",
        ],
    }
}

/// The general parameters, and `api_key`, which hosted OSRM-compatible
/// services take and clients such as the QGIS OSRM plugin send (ignored).
const GENERAL_PARAMETERS: [&str; 10] = [
    "bearings",
    "radiuses",
    "generate_hints",
    "hints",
    "approaches",
    "exclude",
    "snapping",
    "skip_waypoints",
    "format",
    "api_key",
];

/// Parses the query of a `service` request with `count` coordinates.
pub fn parse_options(
    service: Service,
    count: usize,
    query: &[(String, String)],
) -> Result<Options, OsrmError> {
    let mut options = Options {
        output: Output::default(),
        table_durations: true,
        number: 1,
        roundtrip: true,
        ..Options::default()
    };
    let mut table_annotations_set = false;
    for (key, value) in query {
        let key = key.as_str();
        if !GENERAL_PARAMETERS.contains(&key) && !service_parameters(service).contains(&key) {
            return Err(OsrmError::new(
                "InvalidQuery",
                format!("unknown query parameter `{key}`"),
            ));
        }
        let value = value.as_str();
        match key {
            "bearings" => {
                options.general.bearings = per_coordinate(key, value, count, parse_bearing)?;
            }
            "radiuses" => {
                options.general.radiuses = per_coordinate(key, value, count, |text| {
                    if text == "unlimited" {
                        return Some(None);
                    }
                    let metres: f64 = text.parse().ok()?;
                    (metres.is_finite() && metres >= 0.0).then_some(Some(metres))
                })?;
            }
            "api_key" => {}
            "hints" | "generate_hints" | "snapping" => {
                // Hints name OSRM's own segments; wayfarer correlates every
                // coordinate afresh. Snapping has no `is_startpoint` here.
                if key == "generate_hints" || key == "snapping" {
                    let allowed: &[&str] = if key == "snapping" {
                        &["default", "any"]
                    } else {
                        &["true", "false"]
                    };
                    if !allowed.contains(&value) {
                        return Err(invalid_value(key, value));
                    }
                }
            }
            "approaches" => {
                let parsed = per_coordinate(key, value, count, |text| {
                    matches!(text, "curb" | "unrestricted").then_some(text == "curb")
                })?;
                if parsed.iter().flatten().any(|curb| *curb) {
                    options.ignored.push("approaches=curb");
                }
            }
            "exclude" => {
                options.general.exclude = value
                    .split(',')
                    .filter(|class| !class.is_empty() && *class != "none")
                    .map(|class| match class {
                        "toll" | "motorway" | "ferry" => Ok(class.to_string()),
                        _ => Err(OsrmError::new(
                            "InvalidValue",
                            format!(
                                "exclude class `{class}` is not supported (toll, motorway, ferry)"
                            ),
                        )),
                    })
                    .collect::<Result<_, _>>()?;
            }
            "skip_waypoints" => options.general.skip_waypoints = parse_bool(key, value)?,
            "format" => {
                if value != "json" {
                    return Err(OsrmError::new(
                        "InvalidOptions",
                        "only the json format is supported",
                    ));
                }
            }
            "alternatives" => {
                options.alternatives = match value {
                    "true" => 1,
                    "false" => 0,
                    number => number
                        .parse::<usize>()
                        .map_err(|_| invalid_value(key, value))?
                        .min(3),
                };
            }
            "steps" => options.output.steps = parse_bool(key, value)?,
            "geometries" => {
                options.output.geometries = match value {
                    "polyline" => Geometries::Polyline,
                    "polyline6" => Geometries::Polyline6,
                    "geojson" => Geometries::GeoJson,
                    _ => return Err(invalid_value(key, value)),
                };
            }
            "overview" => {
                options.output.overview = match value {
                    "simplified" => Overview::Simplified,
                    "full" => Overview::Full,
                    "false" => Overview::False,
                    _ => return Err(invalid_value(key, value)),
                };
            }
            "annotations" if service == Service::Table => {
                table_annotations_set = true;
                options.table_durations = false;
                for part in value.split(',') {
                    match part {
                        "duration" => options.table_durations = true,
                        "distance" => options.table_distances = true,
                        _ => return Err(invalid_value(key, value)),
                    }
                }
            }
            "annotations" => {
                let annotations = &mut options.output.annotations;
                *annotations = Annotations::default();
                for part in value.split(',') {
                    match part {
                        "true" => {
                            *annotations = Annotations {
                                distance: true,
                                duration: true,
                                speed: true,
                                weight: true,
                            };
                        }
                        "false" => {}
                        "distance" => annotations.distance = true,
                        "duration" => annotations.duration = true,
                        "speed" => annotations.speed = true,
                        "weight" => annotations.weight = true,
                        "nodes" | "datasources" => {
                            return Err(OsrmError::new(
                                "InvalidOptions",
                                format!(
                                    "annotations={part} is not supported (distance, duration, \
                                     speed, weight)"
                                ),
                            ));
                        }
                        _ => return Err(invalid_value(key, value)),
                    }
                }
            }
            "continue_straight" => {
                if !matches!(value, "default" | "true" | "false") {
                    return Err(invalid_value(key, value));
                }
                if value != "default" {
                    options.ignored.push("continue_straight");
                }
            }
            "waypoints" => {
                let indexes = parse_indexes(key, value, count)?;
                if indexes != (0..count).collect::<Vec<_>>() {
                    return Err(OsrmError::new(
                        "InvalidOptions",
                        "waypoints other than every coordinate are not supported",
                    ));
                }
            }
            "sources" => {
                options.sources = (value != "all")
                    .then(|| parse_indexes(key, value, count))
                    .transpose()?;
            }
            "destinations" => {
                options.destinations = (value != "all")
                    .then(|| parse_indexes(key, value, count))
                    .transpose()?;
            }
            "fallback_speed" => {
                let speed: f64 = value.parse().map_err(|_| invalid_value(key, value))?;
                if !(speed.is_finite() && speed > 0.0) {
                    return Err(invalid_value(key, value));
                }
                options.fallback_speed = Some(speed);
            }
            "fallback_coordinate" => {
                options.fallback_snapped = match value {
                    "input" => false,
                    "snapped" => true,
                    _ => return Err(invalid_value(key, value)),
                };
            }
            "scale_factor" => {
                let factor: f64 = value.parse().map_err(|_| invalid_value(key, value))?;
                if !(factor.is_finite() && factor > 0.0) {
                    return Err(invalid_value(key, value));
                }
                options.scale_factor = Some(factor);
            }
            "number" => {
                options.number = value
                    .parse::<usize>()
                    .ok()
                    .filter(|number| *number >= 1)
                    .ok_or_else(|| invalid_value(key, value))?;
                if options.number > wayfarer::limits::MAX_REQUEST_CANDIDATES {
                    return Err(OsrmError::new(
                        "TooBig",
                        format!(
                            "number is at most {}",
                            wayfarer::limits::MAX_REQUEST_CANDIDATES
                        ),
                    ));
                }
            }
            "roundtrip" => options.roundtrip = parse_bool(key, value)?,
            "source" => {
                options.source_first = match value {
                    "any" => false,
                    "first" => true,
                    _ => return Err(invalid_value(key, value)),
                };
            }
            "destination" => {
                options.destination_last = match value {
                    "any" => false,
                    "last" => true,
                    _ => return Err(invalid_value(key, value)),
                };
            }
            "timestamps" => {
                let timestamps: Vec<i64> = value
                    .split(';')
                    .map(|text| text.parse::<i64>().map_err(|_| invalid_value(key, value)))
                    .collect::<Result<_, _>>()?;
                if timestamps.len() != count {
                    return Err(count_mismatch(key));
                }
                if timestamps.windows(2).any(|pair| pair[1] < pair[0]) {
                    return Err(OsrmError::new(
                        "InvalidValue",
                        "timestamps must not decrease",
                    ));
                }
                options.timestamps = Some(timestamps);
            }
            "gaps" => {
                options.gaps_ignore = match value {
                    "split" => false,
                    "ignore" => true,
                    _ => return Err(invalid_value(key, value)),
                };
            }
            "tidy" => {
                if parse_bool(key, value)? {
                    options.ignored.push("tidy");
                }
            }
            _ => unreachable!("checked against the parameter lists"),
        }
    }
    if service == Service::Table && !table_annotations_set {
        options.table_durations = true;
    }
    Ok(options)
}

fn invalid_value(key: &str, value: &str) -> OsrmError {
    OsrmError::new("InvalidValue", format!("`{key}={value}` is not valid"))
}

fn count_mismatch(key: &str) -> OsrmError {
    OsrmError::new(
        "InvalidOptions",
        format!("{key} must have one entry per coordinate"),
    )
}

fn parse_bool(key: &str, value: &str) -> Result<bool, OsrmError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(invalid_value(key, value)),
    }
}

/// `value,range` in degrees.
fn parse_bearing(text: &str) -> Option<(u16, u16)> {
    let (value, range) = text.split_once(',')?;
    let value: u16 = value.parse().ok()?;
    let range: u16 = range.parse().ok()?;
    (value <= 360 && range <= 180).then_some((value % 360, range))
}

/// A `;`-separated list with one entry per coordinate, empty entries none.
fn per_coordinate<T>(
    key: &str,
    value: &str,
    count: usize,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Vec<Option<T>>, OsrmError> {
    let entries: Vec<&str> = value.split(';').collect();
    if entries.len() != count {
        return Err(count_mismatch(key));
    }
    entries
        .into_iter()
        .map(|entry| {
            if entry.is_empty() {
                Ok(None)
            } else {
                parse(entry)
                    .map(Some)
                    .ok_or_else(|| invalid_value(key, entry))
            }
        })
        .collect()
}

/// `;`-separated coordinate indexes, each below `count`.
fn parse_indexes(key: &str, value: &str, count: usize) -> Result<Vec<usize>, OsrmError> {
    value
        .split(';')
        .map(|text| {
            text.parse::<usize>()
                .ok()
                .filter(|index| *index < count)
                .ok_or_else(|| invalid_value(key, value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn coordinates_parse_in_every_form() {
        let points = parse_coordinates("7.4275,43.7397;7.416,43.729").unwrap();
        assert_eq!(
            points,
            [GeoPoint::new(43.7397, 7.4275), GeoPoint::new(43.729, 7.416)]
        );
        assert_eq!(parse_coordinates("7.4275,43.7397.json").unwrap().len(), 1);
        assert_eq!(
            parse_coordinates("polyline(_p~iF~ps|U_ulLnnqC)").unwrap(),
            [GeoPoint::new(38.5, -120.2), GeoPoint::new(40.7, -120.95)]
        );
        let six = super::super::geometry::encode_polyline(&points, 6);
        assert_eq!(
            parse_coordinates(&format!("polyline6({six})")).unwrap(),
            points
        );
        assert_eq!(parse_coordinates("1,2;x,3").unwrap_err().code, "InvalidUrl");
        assert_eq!(parse_coordinates("1,2;3").unwrap_err().code, "InvalidUrl");
        assert_eq!(parse_coordinates("").unwrap_err().code, "InvalidUrl");
        assert_eq!(parse_coordinates("1,91").unwrap_err().code, "InvalidValue");
        assert_eq!(parse_coordinates("181,1").unwrap_err().code, "InvalidValue");
        assert_eq!(
            parse_coordinates("1,2.flatbuffers").unwrap_err().code,
            "InvalidOptions"
        );
    }

    #[test]
    fn profiles_map_osrm_names() {
        assert_eq!(parse_profile("driving").unwrap(), MobilityProfile::Wheeled);
        assert_eq!(parse_profile("car").unwrap(), MobilityProfile::Wheeled);
        assert_eq!(parse_profile("foot").unwrap(), MobilityProfile::OnFoot);
        assert_eq!(parse_profile("walking").unwrap(), MobilityProfile::OnFoot);
        assert_eq!(parse_profile("cycling").unwrap(), MobilityProfile::Bicycle);
        assert_eq!(parse_profile("bike").unwrap(), MobilityProfile::Bicycle);
        assert_eq!(parse_profile("tracked").unwrap(), MobilityProfile::Tracked);
        assert_eq!(parse_profile("truck").unwrap(), MobilityProfile::Truck);
        assert_eq!(parse_profile("boat").unwrap_err().code, "InvalidUrl");
        assert_eq!(travel_mode(MobilityProfile::Legged), "walking");
    }

    #[test]
    fn route_options_parse() {
        let options = parse_options(
            Service::Route,
            2,
            &query(&[
                ("alternatives", "5"),
                ("steps", "true"),
                ("geometries", "geojson"),
                ("overview", "full"),
                ("annotations", "duration,distance"),
                ("continue_straight", "true"),
                ("hints", ";"),
                ("bearings", "90,20;"),
                ("radiuses", "unlimited;20.5"),
                ("exclude", "toll,ferry"),
                ("waypoints", "0;1"),
            ]),
        )
        .unwrap();
        assert_eq!(options.alternatives, 3);
        assert!(options.output.steps);
        assert_eq!(options.output.geometries, Geometries::GeoJson);
        assert_eq!(options.output.overview, Overview::Full);
        assert!(options.output.annotations.distance && options.output.annotations.duration);
        assert!(!options.output.annotations.speed);
        assert_eq!(options.ignored, ["continue_straight"]);
        assert_eq!(options.general.bearings, [Some((90, 20)), None]);
        assert_eq!(options.general.radiuses, [Some(None), Some(Some(20.5))]);
        assert_eq!(options.general.max_radius_m(), Some(10_000));
        let mut costing = RouteCostingOptions::default();
        options.general.apply_exclude(&mut costing);
        assert_eq!((costing.avoid_tolls, costing.avoid_ferries), (1.0, 1.0));
        assert_eq!(costing.avoid_motorways, 0.0);

        let defaults = parse_options(Service::Route, 2, &[]).unwrap();
        assert_eq!(defaults.alternatives, 0);
        assert_eq!(defaults.output, Output::default());
        assert_eq!(defaults.general.max_radius_m(), None);
        assert_eq!(
            parse_options(Service::Route, 2, &query(&[("alternatives", "true")]))
                .unwrap()
                .alternatives,
            1
        );
    }

    #[test]
    fn bad_options_get_osrm_codes() {
        let code = |service, pairs: &[(&str, &str)]| {
            parse_options(service, 2, &query(pairs)).unwrap_err().code
        };
        assert_eq!(code(Service::Route, &[("unknown", "1")]), "InvalidQuery");
        assert_eq!(code(Service::Route, &[("number", "1")]), "InvalidQuery");
        assert_eq!(code(Service::Route, &[("steps", "yes")]), "InvalidValue");
        assert_eq!(
            code(Service::Route, &[("bearings", "90,20")]),
            "InvalidOptions"
        );
        assert_eq!(
            code(Service::Route, &[("bearings", "400,20;")]),
            "InvalidValue"
        );
        assert_eq!(
            code(Service::Route, &[("radiuses", "-1;1")]),
            "InvalidValue"
        );
        assert_eq!(
            code(Service::Route, &[("exclude", "unpaved")]),
            "InvalidValue"
        );
        assert_eq!(
            code(Service::Route, &[("annotations", "nodes")]),
            "InvalidOptions"
        );
        assert_eq!(
            code(Service::Route, &[("waypoints", "0")]),
            "InvalidOptions"
        );
        assert_eq!(
            code(Service::Route, &[("format", "flatbuffers")]),
            "InvalidOptions"
        );
        assert_eq!(code(Service::Table, &[("sources", "2")]), "InvalidValue");
        assert_eq!(
            code(Service::Table, &[("annotations", "speed")]),
            "InvalidValue"
        );
        assert_eq!(
            code(Service::Table, &[("fallback_speed", "0")]),
            "InvalidValue"
        );
        assert_eq!(code(Service::Nearest, &[("number", "0")]), "InvalidValue");
        assert_eq!(code(Service::Nearest, &[("number", "65")]), "TooBig");
        assert_eq!(
            code(Service::Match, &[("timestamps", "1")]),
            "InvalidOptions"
        );
        assert_eq!(
            code(Service::Match, &[("timestamps", "5;4")]),
            "InvalidValue"
        );
        assert_eq!(code(Service::Trip, &[("source", "last")]), "InvalidValue");
    }

    #[test]
    fn table_trip_and_match_options_parse() {
        let table = parse_options(
            Service::Table,
            3,
            &query(&[
                ("sources", "0;2"),
                ("destinations", "all"),
                ("annotations", "distance"),
                ("fallback_speed", "10"),
                ("fallback_coordinate", "snapped"),
                ("scale_factor", "2"),
            ]),
        )
        .unwrap();
        assert_eq!(table.sources, Some(vec![0, 2]));
        assert_eq!(table.destinations, None);
        assert!(table.table_distances && !table.table_durations);
        assert_eq!(table.fallback_speed, Some(10.0));
        assert!(table.fallback_snapped);
        assert_eq!(table.scale_factor, Some(2.0));
        let table = parse_options(Service::Table, 3, &[]).unwrap();
        assert!(table.table_durations && !table.table_distances);

        let trip = parse_options(
            Service::Trip,
            3,
            &query(&[
                ("roundtrip", "false"),
                ("source", "first"),
                ("destination", "last"),
            ]),
        )
        .unwrap();
        assert!(!trip.roundtrip && trip.source_first && trip.destination_last);
        assert!(parse_options(Service::Trip, 3, &[]).unwrap().roundtrip);

        let matched = parse_options(
            Service::Match,
            3,
            &query(&[
                ("timestamps", "10;10;25"),
                ("gaps", "ignore"),
                ("tidy", "true"),
            ]),
        )
        .unwrap();
        assert_eq!(matched.timestamps, Some(vec![10, 10, 25]));
        assert!(matched.gaps_ignore);
        assert_eq!(matched.ignored, ["tidy"]);
    }
}
