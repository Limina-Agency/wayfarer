//! Geometry for OSRM responses: encoded polylines at precision 5 and 6,
//! GeoJSON line strings, bearings and the simplified overview.

use serde_json::{Value, json};
use wayfarer::GeoPoint;
use wayfarer_package::math;

/// How a response carries geometry (`geometries=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Geometries {
    /// Google's encoded polyline at precision 5 (OSRM's default).
    #[default]
    Polyline,
    /// The same at precision 6.
    Polyline6,
    /// A GeoJSON `LineString`.
    GeoJson,
}

impl Geometries {
    /// `points` in this format.
    pub fn encode(self, points: &[GeoPoint]) -> Value {
        match self {
            Self::Polyline => Value::String(encode_polyline(points, 5)),
            Self::Polyline6 => Value::String(encode_polyline(points, 6)),
            Self::GeoJson => json!({
                "type": "LineString",
                "coordinates": points.iter().map(|point| lng_lat(*point)).collect::<Vec<_>>(),
            }),
        }
    }
}

/// `[lng, lat]`, rounded to six decimals as OSRM writes locations.
pub fn lng_lat(point: GeoPoint) -> Value {
    json!([round_to(point.lng, 6), round_to(point.lat, 6)])
}

/// `value` rounded to `decimals` decimals.
pub fn round_to(value: f64, decimals: u32) -> f64 {
    let scale = power_of_ten(decimals);
    (value * scale).round() / scale
}

/// `10^exponent`, exact for the small exponents used here (multiplied, not
/// `powi`, whose rounding depends on the build).
fn power_of_ten(exponent: u32) -> f64 {
    (0..exponent).fold(1.0, |scale, _| scale * 10.0)
}

/// The encoded polyline of `points` (latitude first) at `precision`
/// decimals: 5 is OSRM's `polyline`, 6 its `polyline6`.
pub fn encode_polyline(points: &[GeoPoint], precision: u32) -> String {
    let scale = power_of_ten(precision);
    let mut encoded = String::with_capacity(points.len() * 6);
    let (mut previous_lat, mut previous_lng) = (0_i64, 0_i64);
    for point in points {
        let lat = (point.lat * scale).round() as i64;
        let lng = (point.lng * scale).round() as i64;
        push_value(&mut encoded, lat - previous_lat);
        push_value(&mut encoded, lng - previous_lng);
        (previous_lat, previous_lng) = (lat, lng);
    }
    encoded
}

fn push_value(out: &mut String, value: i64) {
    let mut rest = ((value << 1) ^ (value >> 63)) as u64;
    while rest >= 0x20 {
        out.push(char::from((0x20 | (rest & 0x1f)) as u8 + 63));
        rest >>= 5;
    }
    out.push(char::from(rest as u8 + 63));
}

/// The points of an encoded polyline at `precision` decimals; none when it
/// is malformed or a point is out of range.
pub fn decode_polyline(encoded: &str, precision: u32) -> Option<Vec<GeoPoint>> {
    let scale = power_of_ten(precision);
    let bytes = encoded.as_bytes();
    let mut points = Vec::new();
    let (mut lat, mut lng) = (0_i64, 0_i64);
    let mut at = 0;
    while at < bytes.len() {
        lat = lat.checked_add(read_value(bytes, &mut at)?)?;
        lng = lng.checked_add(read_value(bytes, &mut at)?)?;
        let point = GeoPoint::new(lat as f64 / scale, lng as f64 / scale);
        if !(-90.0..=90.0).contains(&point.lat) || !(-180.0..=180.0).contains(&point.lng) {
            return None;
        }
        points.push(point);
    }
    Some(points)
}

fn read_value(bytes: &[u8], at: &mut usize) -> Option<i64> {
    let mut value = 0_u64;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*at)?;
        if !(63..=126).contains(&byte) || shift > 60 {
            return None;
        }
        let chunk = u64::from(byte - 63);
        value |= (chunk & 0x1f) << shift;
        shift += 5;
        *at += 1;
        if chunk < 0x20 {
            break;
        }
    }
    let value = (value >> 1) as i64 ^ -((value & 1) as i64);
    Some(value)
}

/// The initial bearing from `from` to `to`, clockwise from true north, in
/// whole degrees 0 to 359 (with the package's portable math, so the same
/// on every platform).
pub fn bearing(from: GeoPoint, to: GeoPoint) -> u16 {
    let (lat1, lat2) = (from.lat.to_radians(), to.lat.to_radians());
    let delta = (to.lng - from.lng).to_radians();
    let y = math::sin(delta) * math::cos(lat2);
    let x =
        math::cos(lat1) * math::sin(lat2) - math::sin(lat1) * math::cos(lat2) * math::cos(delta);
    let degrees = math::atan2(y, x).to_degrees().rem_euclid(360.0).round();
    (degrees as u16) % 360
}

/// The bearing of travel into `points[index]`: from the nearest earlier
/// distinct point. None at the start.
pub fn bearing_before(points: &[GeoPoint], index: usize) -> Option<u16> {
    let at = *points.get(index)?;
    points[..index]
        .iter()
        .rev()
        .find(|point| **point != at)
        .map(|point| bearing(*point, at))
}

/// The bearing of travel out of `points[index]`: towards the nearest later
/// distinct point. None at the end.
pub fn bearing_after(points: &[GeoPoint], index: usize) -> Option<u16> {
    let at = *points.get(index)?;
    points[index + 1..]
        .iter()
        .find(|point| **point != at)
        .map(|point| bearing(at, *point))
}

/// The tolerance of the `simplified` overview, in metres.
pub const SIMPLIFY_TOLERANCE_M: f64 = 5.0;

/// `points` simplified with Ramer–Douglas–Peucker at `tolerance_m`, ends
/// kept.
pub fn simplify(points: &[GeoPoint], tolerance_m: f64) -> Vec<GeoPoint> {
    if points.len() < 3 {
        return points.to_vec();
    }
    // A local equirectangular projection in metres is plenty for deciding
    // which points to drop.
    let lat0 = math::cos(points[0].lat.to_radians());
    let project = |point: &GeoPoint| {
        (
            point.lng.to_radians() * lat0 * 6_371_008.8,
            point.lat.to_radians() * 6_371_008.8,
        )
    };
    let projected: Vec<(f64, f64)> = points.iter().map(project).collect();
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0, points.len() - 1)];
    while let Some((first, last)) = stack.pop() {
        if last <= first + 1 {
            continue;
        }
        let (mut farthest, mut farthest_distance) = (first, 0.0);
        for index in first + 1..last {
            let distance = segment_distance(projected[index], projected[first], projected[last]);
            if distance > farthest_distance {
                (farthest, farthest_distance) = (index, distance);
            }
        }
        if farthest_distance > tolerance_m {
            keep[farthest] = true;
            stack.push((first, farthest));
            stack.push((farthest, last));
        }
    }
    points
        .iter()
        .zip(keep)
        .filter(|(_, keep)| *keep)
        .map(|(point, _)| *point)
        .collect()
}

fn segment_distance(point: (f64, f64), start: (f64, f64), end: (f64, f64)) -> f64 {
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared == 0.0 {
        0.0
    } else {
        (((point.0 - start.0) * dx + (point.1 - start.1) * dy) / length_squared).clamp(0.0, 1.0)
    };
    let (x, y) = (start.0 + t * dx, start.1 + t * dy);
    let (dx, dy) = (point.0 - x, point.1 - y);
    (dx * dx + dy * dy).sqrt()
}

/// `points` joined end to start, without repeating the point where one part
/// ends and the next begins.
pub fn join<'a>(parts: impl IntoIterator<Item = &'a [GeoPoint]>) -> Vec<GeoPoint> {
    let mut joined: Vec<GeoPoint> = Vec::new();
    for part in parts {
        let skip = usize::from(joined.last().is_some() && joined.last() == part.first());
        joined.extend_from_slice(&part[skip.min(part.len())..]);
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polylines_match_the_reference_vector() {
        // Google's example: (38.5, -120.2), (40.7, -120.95), (43.252, -126.453).
        let points = [
            GeoPoint::new(38.5, -120.2),
            GeoPoint::new(40.7, -120.95),
            GeoPoint::new(43.252, -126.453),
        ];
        assert_eq!(encode_polyline(&points, 5), "_p~iF~ps|U_ulLnnqC_mqNvxq`@");
        assert_eq!(
            decode_polyline("_p~iF~ps|U_ulLnnqC_mqNvxq`@", 5).unwrap(),
            points
        );
        // Precision 6 agrees with the engine's own encoder.
        assert_eq!(
            encode_polyline(&points, 6),
            wayfarer::geometry::encode_polyline6(&points)
        );
        assert_eq!(
            decode_polyline(&encode_polyline(&points, 6), 6).unwrap(),
            points
        );
        assert!(decode_polyline("_p~iF", 5).is_none());
        assert!(decode_polyline("!!", 5).is_none());
        assert_eq!(encode_polyline(&[], 5), "");
    }

    #[test]
    fn geojson_is_lng_lat() {
        let value = Geometries::GeoJson.encode(&[GeoPoint::new(43.1234567, 7.1)]);
        assert_eq!(value["type"], "LineString");
        assert_eq!(value["coordinates"][0], json!([7.1, 43.123457]));
    }

    #[test]
    fn bearings_are_clockwise_from_north() {
        let origin = GeoPoint::new(0.0, 0.0);
        assert_eq!(bearing(origin, GeoPoint::new(1.0, 0.0)), 0);
        assert_eq!(bearing(origin, GeoPoint::new(0.0, 1.0)), 90);
        assert_eq!(bearing(origin, GeoPoint::new(-1.0, 0.0)), 180);
        assert_eq!(bearing(origin, GeoPoint::new(0.0, -1.0)), 270);
        let line = [origin, origin, GeoPoint::new(0.0, 1.0)];
        assert_eq!(bearing_before(&line, 0), None);
        assert_eq!(bearing_after(&line, 0), Some(90));
        assert_eq!(bearing_before(&line, 2), Some(90));
        assert_eq!(bearing_after(&line, 2), None);
    }

    #[test]
    fn simplify_drops_points_within_tolerance() {
        let line = [
            GeoPoint::new(0.0, 0.0),
            GeoPoint::new(0.000_01, 0.001),
            GeoPoint::new(0.0, 0.002),
            GeoPoint::new(0.001, 0.002),
        ];
        // The second point is about a metre off the line; the corner stays.
        assert_eq!(simplify(&line, 5.0), [line[0], line[2], line[3]]);
        assert_eq!(simplify(&line, 0.1), line);
    }

    #[test]
    fn join_skips_shared_points() {
        let (a, b, c) = (
            GeoPoint::new(0.0, 0.0),
            GeoPoint::new(0.0, 1.0),
            GeoPoint::new(0.0, 2.0),
        );
        assert_eq!(join([&[a, b][..], &[b, c][..]]), [a, b, c]);
        assert_eq!(join([&[a][..], &[][..], &[c][..]]), [a, c]);
    }
}
