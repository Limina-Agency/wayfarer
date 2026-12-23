//! Geometry helpers: fixed-point coordinates, path lengths and headings.

use super::*;

const COORD_SCALE: f64 = 1e7;

pub(crate) fn to_fixed(value: f64) -> i32 {
    // `f64::round` (half away from zero) is a library call where the target
    // has no instruction for it; what truncation leaves is exact, so it tells
    // the same.
    let scaled = value * COORD_SCALE;
    let whole = scaled as i64;
    let rest = scaled - whole as f64;
    whole
        .saturating_add(i64::from(rest >= 0.5) - i64::from(rest <= -0.5))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// The coordinate of a fixed-point value, as the line network computes it.
pub(crate) fn from_fixed(value: i32) -> f64 {
    f64::from(value) / COORD_SCALE
}

/// The haversine length of the polyline (geo's mean Earth radius), summed
/// segment by segment as geo's `Haversine.length` of a `LineString` does, with
/// deterministic trigonometry.
pub(crate) fn calculate_path_distance(points: impl Points) -> f64 {
    let mut length = 0.0;
    for index in 1..points.len() {
        length += math::haversine_m(
            points.at(index - 1),
            points.at(index),
            wayfarer_package::format::EARTH_RADIUS_M,
        );
    }
    length
}

/// A point of a polyline and what of it the lengths of the steps before and
/// after it take: [`math::haversine_m`] with each latitude's cosine computed
/// once.
pub(crate) struct LengthPoint {
    lat: f64,
    lng: f64,
    cos_lat: f64,
}

impl LengthPoint {
    pub(crate) fn new((lat, lng): (f64, f64)) -> Self {
        Self {
            lat,
            lng,
            cos_lat: math::cos(lat.to_radians()),
        }
    }

    /// The step's length, bit for bit as [`calculate_path_distance`] adds it.
    pub(crate) fn distance_to(&self, to: &Self) -> f64 {
        let half_dlat = math::sin((to.lat - self.lat).to_radians() / 2.0);
        let half_dlng = math::sin((to.lng - self.lng).to_radians() / 2.0);
        let a = half_dlat * half_dlat + self.cos_lat * to.cos_lat * half_dlng * half_dlng;
        wayfarer_package::format::EARTH_RADIUS_M * (2.0 * math::asin(a.sqrt()))
    }
}

/// A polyline's points by index: a slice, or a shared info's
/// [`InfoGeometry`].
pub(crate) trait Points: Copy {
    fn len(&self) -> usize;
    fn at(&self, index: usize) -> (f64, f64);
}

impl Points for &[(f64, f64)] {
    fn len(&self) -> usize {
        <[(f64, f64)]>::len(self)
    }

    fn at(&self, index: usize) -> (f64, f64) {
        self[index]
    }
}

impl<const N: usize> Points for &[(f64, f64); N] {
    fn len(&self) -> usize {
        N
    }

    fn at(&self, index: usize) -> (f64, f64) {
        self[index]
    }
}

impl Points for &Vec<(f64, f64)> {
    fn len(&self) -> usize {
        Vec::len(self)
    }

    fn at(&self, index: usize) -> (f64, f64) {
        self[index]
    }
}

impl Points for InfoGeometry<'_> {
    fn len(&self) -> usize {
        InfoGeometry::len(self)
    }

    fn at(&self, index: usize) -> (f64, f64) {
        self.get(index)
    }
}

pub(crate) fn edge_headings_deg(
    geometry: impl Points,
    direction: TraversalDirection,
) -> Option<(Option<u16>, Option<u16>)> {
    if geometry.len() < 2 {
        return None;
    }
    if geometry.len() == 2 {
        // The one step is both the first and the last.
        let (from, to) = match direction {
            TraversalDirection::Forward => (0, 1),
            TraversalDirection::Backward => (1, 0),
        };
        let heading = heading_between(geometry.at(from), geometry.at(to));
        return Some((heading, heading));
    }
    let start = match direction {
        TraversalDirection::Forward => heading_from_iter(
            (0..geometry.len() - 1).map(|index| (index, index + 1)),
            geometry,
        ),
        TraversalDirection::Backward => heading_from_iter(
            (1..geometry.len()).rev().map(|index| (index, index - 1)),
            geometry,
        ),
    };
    let end = match direction {
        TraversalDirection::Forward => heading_from_iter(
            (1..geometry.len()).rev().map(|index| (index - 1, index)),
            geometry,
        ),
        TraversalDirection::Backward => heading_from_iter(
            (0..geometry.len() - 1).map(|index| (index + 1, index)),
            geometry,
        ),
    };
    Some((start, end))
}

fn heading_from_iter<I>(pairs: I, geometry: impl Points) -> Option<u16>
where
    I: IntoIterator<Item = (usize, usize)>,
{
    for (from, to) in pairs {
        let Some(heading) = heading_between(geometry.at(from), geometry.at(to)) else {
            continue;
        };
        return Some(heading);
    }
    None
}

fn heading_between(from: (f64, f64), to: (f64, f64)) -> Option<u16> {
    let avg_lat = ((from.0 + to.0) * 0.5).to_radians();
    let dx = (to.1 - from.1) * math::cos(avg_lat);
    let dy = to.0 - from.0;
    if dx.abs() < f64::EPSILON && dy.abs() < f64::EPSILON {
        return None;
    }
    let mut degrees = math::atan2(dx, dy).to_degrees();
    if degrees < 0.0 {
        degrees += 360.0;
    }
    Some((degrees.round() as u16) % 360)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_points_round_half_away_from_zero_and_saturate() {
        let rounded = |value: f64| (value * COORD_SCALE).round() as i32;
        let mut state = 3u64;
        for case in 0..100_000 {
            state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            let value = match case % 4 {
                0 => f64::from_bits(state),
                1 => state as i64 as f64 / (1u64 << 56) as f64,
                // Halves of the last place.
                2 => ((state >> 40) as f64 - 8_388_607.5) / COORD_SCALE,
                _ => f64::from((state >> 32) as i32) / COORD_SCALE,
            };
            assert_eq!(to_fixed(value), rounded(value), "{value}");
        }
        for value in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -0.0,
            1e300,
            214.748_364_75,
        ] {
            assert_eq!(to_fixed(value), rounded(value), "{value}");
        }
    }

    #[test]
    fn step_lengths_are_the_path_length_s_bit_for_bit() {
        let mut state = 5u64;
        let mut coordinate = |span: f64| {
            state = state.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            ((state >> 11) as f64 / (1u64 << 53) as f64 - 0.5) * span
        };
        for case in 0..2_000 {
            let base = (coordinate(180.0), coordinate(360.0));
            let span = [1e-4, 1e-2, 1.0][case % 3];
            let points = [(); 5].map(|()| (base.0 + coordinate(span), base.1 + coordinate(span)));
            let steps = points.map(LengthPoint::new);
            let length = steps
                .windows(2)
                .fold(0.0, |length, step| length + step[0].distance_to(&step[1]));
            assert_eq!(length.to_bits(), calculate_path_distance(&points).to_bits());
        }
    }
}
