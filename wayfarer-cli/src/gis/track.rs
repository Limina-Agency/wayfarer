//! GPS tracks for map matching: GPX tracks, GeoJSON lines (with
//! `coordTimes`) or points, and CSV point rows. Each line is one track;
//! points form one track in file order, or one per value of a group field
//! (a vehicle or team id).

use std::path::Path;

use clap::Args;
use serde_json::Value;
use wayfarer::{GeoPoint, NavigationPositionSample};

use super::geojson::parse_time_value;
use super::{ColumnArgs, InputFeature, InputGeometry, read_features};
use crate::Failure;

/// How a track layer's points are read.
#[derive(Debug, Clone, Default, Args)]
pub(crate) struct TrackArgs {
    #[command(flatten)]
    pub(crate) columns: ColumnArgs,
    /// The property or CSV column with each point's time (ISO 8601 or epoch
    /// seconds or milliseconds; default: time, timestamp, datetime or
    /// sampled_at).
    #[arg(long, value_name = "NAME")]
    pub(crate) time_field: Option<String>,
    /// The property or CSV column that splits a point layer into tracks (a
    /// vehicle or team id); without it, the points are one track.
    #[arg(long, value_name = "NAME")]
    pub(crate) group_field: Option<String>,
}

/// One track: its id (the line's id or name, the group's value, or its
/// index) and its samples in order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Track {
    pub(crate) id: Value,
    pub(crate) samples: Vec<NavigationPositionSample>,
}

const TIME_NAMES: [&str; 5] = ["time", "timestamp", "datetime", "sampled_at", "sampledAtMs"];
const HEADING_NAMES: [&str; 3] = ["heading", "course", "bearing"];
const SPEED_NAMES: [&str; 2] = ["speed", "speed_mps"];
const ACCURACY_NAMES: [&str; 3] = ["accuracy", "hacc", "accuracy_m"];

fn sample(position: GeoPoint, time: Option<i64>) -> NavigationPositionSample {
    NavigationPositionSample {
        position,
        heading_degrees: None,
        speed_meters_per_second: None,
        sampled_at_ms: time,
        accuracy_meters: None,
        provider: None,
    }
}

fn number(feature: &InputFeature, names: &[&str]) -> Option<f64> {
    names.iter().find_map(|name| match feature.property(name)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    })
}

/// The tracks of a layer file (`-` for stdin).
pub(crate) fn read_tracks(path: &Path, args: &TrackArgs) -> Result<Vec<Track>, Failure> {
    let features = read_features(path, &args.columns, args.time_field.as_deref())?;
    tracks_of(&features, args)
        .map_err(|message| Failure::new(format!("{}: {message}", path.display())))
}

fn tracks_of(features: &[InputFeature], args: &TrackArgs) -> Result<Vec<Track>, String> {
    let mut tracks: Vec<Track> = Vec::new();
    let mut point_groups: Vec<(Value, Vec<NavigationPositionSample>)> = Vec::new();
    for (index, feature) in features.iter().enumerate() {
        let fallback = tracks.len();
        let id = || {
            feature
                .id
                .clone()
                .or_else(|| feature.property("name").cloned())
                .unwrap_or_else(|| Value::from(fallback))
        };
        match &feature.geometry {
            Some(InputGeometry::LineString(points)) => {
                let samples = points
                    .iter()
                    .enumerate()
                    .map(|(vertex, point)| {
                        sample(*point, feature.times.get(vertex).copied().flatten())
                    })
                    .collect();
                tracks.push(Track { id: id(), samples });
            }
            Some(InputGeometry::MultiLineString(lines)) => {
                let samples = lines
                    .iter()
                    .flatten()
                    .enumerate()
                    .map(|(vertex, point)| {
                        sample(*point, feature.times.get(vertex).copied().flatten())
                    })
                    .collect();
                tracks.push(Track { id: id(), samples });
            }
            Some(InputGeometry::Point(point)) => {
                let time = match &args.time_field {
                    Some(field) => feature.property(field).and_then(parse_time_value),
                    None => TIME_NAMES
                        .iter()
                        .find_map(|name| feature.property(name).and_then(parse_time_value)),
                }
                .or(feature.times.first().copied().flatten());
                let mut point_sample = sample(*point, time);
                point_sample.heading_degrees = number(feature, &HEADING_NAMES);
                point_sample.speed_meters_per_second = number(feature, &SPEED_NAMES);
                point_sample.accuracy_meters = number(feature, &ACCURACY_NAMES);
                let group = match &args.group_field {
                    Some(field) => feature
                        .property(field)
                        .cloned()
                        .ok_or_else(|| format!("feature {index}: no property `{field}`"))?,
                    None => Value::Null,
                };
                match point_groups.iter_mut().find(|(key, _)| *key == group) {
                    Some((_, samples)) => samples.push(point_sample),
                    None => point_groups.push((group, vec![point_sample])),
                }
            }
            Some(other) => {
                return Err(format!(
                    "feature {index}: a {}, not a track line or point",
                    other.kind()
                ));
            }
            None => {}
        }
    }
    let first_group_index = tracks.len();
    for (offset, (group, samples)) in point_groups.into_iter().enumerate() {
        let id = if group.is_null() {
            Value::from(first_group_index + offset)
        } else {
            group
        };
        tracks.push(Track { id, samples });
    }
    if tracks.is_empty() {
        return Err("no track: the layer has no lines or points".into());
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn point(lng: f64, lat: f64, properties: Vec<(&str, Value)>) -> InputFeature {
        InputFeature {
            id: None,
            geometry: Some(InputGeometry::Point(GeoPoint::new(lat, lng))),
            properties: properties
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect(),
            times: Vec::new(),
        }
    }

    #[test]
    fn lines_are_tracks_with_their_times() {
        let line = InputFeature {
            id: Some(json!("t1")),
            geometry: Some(InputGeometry::LineString(vec![
                GeoPoint::new(50.0, 19.0),
                GeoPoint::new(50.1, 19.1),
            ])),
            properties: Vec::new(),
            times: vec![Some(1000), None],
        };
        let tracks = tracks_of(&[line], &TrackArgs::default()).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, json!("t1"));
        assert_eq!(tracks[0].samples[0].sampled_at_ms, Some(1000));
        assert_eq!(tracks[0].samples[1].sampled_at_ms, None);
    }

    #[test]
    fn points_group_by_a_field_and_read_times_and_headings() {
        let features = vec![
            point(
                19.0,
                50.0,
                vec![
                    ("van", json!("A")),
                    ("time", json!("2024-05-01T10:00:00Z")),
                    ("course", json!(90)),
                ],
            ),
            point(
                19.1,
                50.0,
                vec![("van", json!("B")), ("time", json!(1_714_557_601))],
            ),
            point(
                19.2,
                50.0,
                vec![("van", json!("A")), ("speed", json!("4.5"))],
            ),
        ];
        let args = TrackArgs {
            group_field: Some("van".into()),
            ..TrackArgs::default()
        };
        let tracks = tracks_of(&features, &args).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].id, json!("A"));
        assert_eq!(tracks[0].samples.len(), 2);
        assert_eq!(tracks[0].samples[0].sampled_at_ms, Some(1_714_557_600_000));
        assert_eq!(tracks[0].samples[0].heading_degrees, Some(90.0));
        assert_eq!(tracks[0].samples[1].speed_meters_per_second, Some(4.5));
        assert_eq!(tracks[1].samples[0].sampled_at_ms, Some(1_714_557_601_000));
        let one = tracks_of(&features, &TrackArgs::default()).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].samples.len(), 3);
    }
}
