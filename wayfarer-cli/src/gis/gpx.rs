//! Reads GPX 1.0 and 1.1 (as GPS units, phones and QGIS write it): each
//! waypoint (`<wpt>`) as a point named by its `<name>`, each track
//! (`<trk>`) as a line with its points' `<time>`s (segments joined, in
//! order), each route (`<rte>`) as a line. A small tag scanner, not an XML
//! parser: it reads the elements above and skips everything else.

use serde_json::Value;
use wayfarer::GeoPoint;

use super::time::parse_time_ms;
use super::{InputFeature, InputGeometry, text_value};

/// A start tag: its name (without a namespace prefix), its attributes, and
/// whether it closes itself.
struct Tag<'a> {
    name: &'a str,
    attributes: &'a str,
    self_closing: bool,
    end: bool,
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// The tags of `text`, in order, with the byte offset after each.
fn tags(text: &str) -> impl Iterator<Item = (Tag<'_>, usize)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            let open = at + text[at..].find('<')?;
            let rest = &text[open..];
            // Comments, CDATA and declarations are skipped whole.
            let skip_to = if rest.starts_with("<!--") {
                Some("-->")
            } else if rest.starts_with("<![CDATA[") {
                Some("]]>")
            } else if rest.starts_with("<?") || rest.starts_with("<!") {
                Some(">")
            } else {
                None
            };
            if let Some(terminator) = skip_to {
                at = open + rest.find(terminator)? + terminator.len();
                continue;
            }
            let close = open + rest.find('>')?;
            at = close + 1;
            let inner = &text[open + 1..close];
            let end = inner.starts_with('/');
            let inner = inner.trim_start_matches('/');
            let self_closing = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
            return Some((
                Tag {
                    name: local(&inner[..name_end]),
                    attributes: &inner[name_end..],
                    self_closing,
                    end,
                },
                at,
            ));
        }
    })
}

/// An attribute's value (single or double quotes).
fn attribute<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attributes;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim();
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let value_end = after[1..].find(quote)? + 1;
        if local(key) == name {
            return Some(&after[1..value_end]);
        }
        rest = &after[value_end + 1..];
    }
    None
}

fn unescape(text: &str) -> String {
    text.trim()
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// One point element being read.
#[derive(Default)]
struct PointRead {
    position: Option<GeoPoint>,
    time: Option<i64>,
    name: Option<String>,
    elevation: Option<String>,
}

/// The waypoints, tracks and routes of a GPX text.
pub(crate) fn read(text: &str) -> Result<Vec<InputFeature>, String> {
    let mut waypoints = Vec::new();
    let mut lines = Vec::new();
    let mut seen_gpx = false;
    let mut line: Option<OpenLine<'_>> = None;
    let mut point: Option<(PointRead, &str)> = None;
    // Where the text of the open simple element (name, time, ele) starts.
    let mut text_start: Option<(&str, usize)> = None;
    for (tag, after) in tags(text) {
        if tag.name == "gpx" {
            seen_gpx = true;
        }
        if tag.end {
            match tag.name {
                "name" | "time" | "ele" => {
                    let Some((name, start)) = text_start.take() else {
                        continue;
                    };
                    if name != tag.name {
                        continue;
                    }
                    let close = text[..after].rfind('<').unwrap_or(start);
                    let value = unescape(&text[start..close]);
                    match (&mut point, &mut line, tag.name) {
                        (Some((read, _)), _, "time") => read.time = parse_time_ms(&value),
                        (Some((read, _)), _, "name") => read.name = Some(value),
                        (Some((read, _)), _, "ele") => read.elevation = Some(value),
                        (None, Some(open), "name") => open.name = Some(value),
                        _ => {}
                    }
                }
                "wpt" | "trkpt" | "rtept" => {
                    if let Some((read, kind)) = point.take() {
                        finish_point(read, kind, &mut line, &mut waypoints);
                    }
                }
                "trk" | "rte" => {
                    if let Some(open) = line.take() {
                        lines.push(open);
                    }
                }
                _ => {}
            }
            continue;
        }
        match tag.name {
            "wpt" | "trkpt" | "rtept" => {
                let coordinate = |name: &str| {
                    attribute(tag.attributes, name)
                        .and_then(|value| value.trim().parse::<f64>().ok())
                        .ok_or_else(|| format!("a <{}> without a numeric `{name}`", tag.name))
                };
                let read = PointRead {
                    position: Some(GeoPoint::new(coordinate("lat")?, coordinate("lon")?)),
                    ..PointRead::default()
                };
                if tag.self_closing {
                    finish_point(read, tag.name, &mut line, &mut waypoints);
                } else {
                    point = Some((read, tag.name));
                }
            }
            "trk" | "rte" if !tag.self_closing => {
                line = Some(OpenLine {
                    name: None,
                    points: Vec::new(),
                    times: Vec::new(),
                    kind: tag.name,
                });
            }
            "name" | "time" | "ele" if !tag.self_closing => {
                text_start = Some((tag.name, after));
            }
            _ => {}
        }
    }
    if !seen_gpx {
        return Err("not GPX: no <gpx> element".into());
    }
    let mut features = waypoints;
    for OpenLine {
        name,
        points,
        times,
        kind,
    } in lines
    {
        if points.is_empty() {
            continue;
        }
        let mut properties = vec![("kind".to_string(), Value::from(kind))];
        if let Some(name) = &name {
            properties.push(("name".to_string(), Value::from(name.clone())));
        }
        features.push(InputFeature {
            id: name.map(Value::from),
            geometry: Some(InputGeometry::LineString(points)),
            properties,
            times: if times.iter().any(Option::is_some) {
                times
            } else {
                Vec::new()
            },
        });
    }
    Ok(features)
}

/// The track or route being read: its name, points, their times, and
/// which element it is.
struct OpenLine<'a> {
    name: Option<String>,
    points: Vec<GeoPoint>,
    times: Vec<Option<i64>>,
    kind: &'a str,
}

fn finish_point(
    read: PointRead,
    kind: &str,
    line: &mut Option<OpenLine<'_>>,
    waypoints: &mut Vec<InputFeature>,
) {
    let Some(position) = read.position else {
        return;
    };
    match (kind, line) {
        ("trkpt" | "rtept", Some(open)) => {
            open.points.push(position);
            open.times.push(read.time);
        }
        _ => {
            let mut properties = Vec::new();
            if let Some(name) = &read.name {
                properties.push(("name".to_string(), Value::from(name.clone())));
            }
            if let Some(elevation) = &read.elevation {
                properties.push(("ele".to_string(), text_value(elevation)));
            }
            waypoints.push(InputFeature {
                id: read.name.map(Value::from),
                geometry: Some(InputGeometry::Point(position)),
                properties,
                times: vec![read.time],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GPX: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1" creator="test" xmlns="http://www.topografix.com/GPX/1/1">
  <!-- a <comment> -->
  <wpt lat="50.06" lon="19.94"><ele>210</ele><name>Base &amp; camp</name></wpt>
  <wpt lon='19.95' lat='50.07'/>
  <trk><name>Team 1</name>
    <trkseg>
      <trkpt lat="50.0" lon="19.0"><ele>200</ele><time>2024-05-01T10:00:00Z</time></trkpt>
      <trkpt lat="50.001" lon="19.001"><time>2024-05-01T10:00:05Z</time></trkpt>
    </trkseg>
    <trkseg><trkpt lat="50.002" lon="19.002"/></trkseg>
  </trk>
</gpx>"#;

    #[test]
    fn waypoints_and_tracks_read() {
        let features = read(GPX).unwrap();
        assert_eq!(features.len(), 3);
        assert_eq!(features[0].id, Some(json!("Base & camp")));
        assert_eq!(
            features[0].geometry,
            Some(InputGeometry::Point(GeoPoint::new(50.06, 19.94)))
        );
        assert_eq!(features[0].property("ele"), Some(&json!(210)));
        assert_eq!(
            features[1].geometry,
            Some(InputGeometry::Point(GeoPoint::new(50.07, 19.95)))
        );
        assert_eq!(features[2].id, Some(json!("Team 1")));
        let Some(InputGeometry::LineString(points)) = &features[2].geometry else {
            panic!("not a line");
        };
        assert_eq!(points.len(), 3);
        assert_eq!(
            features[2].times,
            vec![Some(1_714_557_600_000), Some(1_714_557_605_000), None]
        );
    }

    #[test]
    fn non_gpx_and_bad_points_fail() {
        assert!(read("<kml></kml>").is_err());
        assert!(read(r#"<gpx><wpt lat="x" lon="1"/></gpx>"#).is_err());
    }
}
