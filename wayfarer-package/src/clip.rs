//! A compile's clip polygon (FEAT-D2): the area a package is cut to, in one
//! canonical form, so that the same area always cuts the same nodes and has
//! the same hash ([`crate::format::RegionInfo::boundary_hash`]).

use crate::boundary::geometry_rings;

/// The start of the canonical bytes [`ClipPolygon::hash`] covers.
const HASH_DOMAIN: &[u8] = b"wayfarer clip polygon 1\0";

/// A `[lat, lng]` position in 1e-7 degrees, OSM's own precision.
type Position = [i32; 2];

/// An open ring.
type Ring = Vec<Position>;

/// The smallest and largest positions of a box.
type Bounds = [Position; 2];

/// The area of one or more GeoJSON polygons, canonical: positions rounded to
/// 1e-7 degrees, rings open, without repeated positions, starting at their
/// smallest position in the direction that sorts first, and sorted. Where
/// the file starts a ring, which way it runs and the order of rings and
/// features don't change it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipPolygon {
    /// Sets of rings; the area is what any set covers, each by the even-odd
    /// rule over its rings. The polygons of one GeoJSON geometry are in one
    /// set (they may not overlap, and a hole can hold an island). Separate
    /// geometries can overlap, which the even-odd rule would cut out, so
    /// those whose boxes meet are in different sets.
    parts: Vec<Vec<Ring>>,
}

impl ClipPolygon {
    /// The polygons of a GeoJSON geometry, feature or feature collection
    /// (positions `[lng, lat]`).
    pub fn from_geojson(value: &serde_json::Value) -> Result<Self, String> {
        let mut geometries: Vec<Vec<Ring>> = Vec::new();
        for rings in geometry_rings(value)? {
            let mut rings: Vec<_> = rings.iter().filter_map(|ring| canonical(ring)).collect();
            rings.sort_unstable();
            if !rings.is_empty() {
                geometries.push(rings);
            }
        }
        if geometries.is_empty() {
            return Err("it holds no polygon with an area".into());
        }
        geometries.sort_unstable();
        geometries.dedup();
        let mut parts: Vec<(Vec<Bounds>, Vec<Ring>)> = Vec::new();
        for rings in geometries {
            let bounds = bounds(&rings);
            let free = parts
                .iter_mut()
                .find(|(taken, _)| taken.iter().all(|other| !meet(other, &bounds)));
            match free {
                Some((taken, part)) => {
                    taken.push(bounds);
                    part.extend(rings);
                }
                None => parts.push((vec![bounds], rings)),
            }
        }
        let mut parts: Vec<_> = parts.into_iter().map(|(_, rings)| rings).collect();
        for part in &mut parts {
            part.sort_unstable();
        }
        parts.sort_unstable();
        Ok(Self { parts })
    }

    /// The sets of rings, positions as `[lng, lat]` in degrees: the area is
    /// what any set covers, each by the even-odd rule over its rings.
    pub fn parts(&self) -> impl ExactSizeIterator<Item = Vec<Vec<[f64; 2]>>> + '_ {
        let degrees = |e7: i32| f64::from(e7) / 1e7;
        self.parts.iter().map(move |rings| {
            rings
                .iter()
                .map(|ring| {
                    ring.iter()
                        .map(|[lat, lng]| [degrees(*lng), degrees(*lat)])
                        .collect()
                })
                .collect()
        })
    }

    /// The BLAKE3 hash of the canonical form: `wayfarer clip
    /// polygon 1` and a zero byte, then per set
    /// its ring count and per ring its position count (u64) and positions
    /// (latitude and longitude, i32 in 1e-7 degrees), all little-endian.
    pub fn hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(HASH_DOMAIN);
        for rings in &self.parts {
            hasher.update(&(rings.len() as u64).to_le_bytes());
            for ring in rings {
                hasher.update(&(ring.len() as u64).to_le_bytes());
                for value in ring.iter().flatten() {
                    hasher.update(&value.to_le_bytes());
                }
            }
        }
        *hasher.finalize().as_bytes()
    }
}

/// The canonical form of a ring of `(lat, lng)` degrees; `None` when fewer
/// than three positions are left, which enclose nothing.
fn canonical(ring: &[(f64, f64)]) -> Option<Ring> {
    let e7 = |degrees: f64| (degrees * 1e7).round() as i32;
    let mut ring: Ring = ring.iter().map(|(lat, lng)| [e7(*lat), e7(*lng)]).collect();
    ring.dedup();
    while ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
    if ring.len() < 3 {
        return None;
    }
    let start = least_rotation(&ring);
    ring.rotate_left(start);
    let mut reversed = ring.clone();
    reversed.reverse();
    let start = least_rotation(&reversed);
    reversed.rotate_left(start);
    Some(ring.min(reversed))
}

/// Where the rotation of `ring` that sorts first starts, in linear time.
fn least_rotation(ring: &[Position]) -> usize {
    let count = ring.len();
    let (mut a, mut b, mut same) = (0, 1, 0);
    while a < count && b < count && same < count {
        match ring[(a + same) % count].cmp(&ring[(b + same) % count]) {
            std::cmp::Ordering::Equal => {
                same += 1;
                continue;
            }
            // No rotation starting in the compared run of the larger one can
            // be the least.
            std::cmp::Ordering::Greater => a += same + 1,
            std::cmp::Ordering::Less => b += same + 1,
        }
        if a == b {
            b += 1;
        }
        same = 0;
    }
    a.min(b)
}

/// The box around rings: its smallest and largest latitude and longitude.
fn bounds(rings: &[Vec<Position>]) -> [Position; 2] {
    let mut bounds = [[i32::MAX; 2], [i32::MIN; 2]];
    for position in rings.iter().flatten() {
        for axis in 0..2 {
            bounds[0][axis] = bounds[0][axis].min(position[axis]);
            bounds[1][axis] = bounds[1][axis].max(position[axis]);
        }
    }
    bounds
}

/// Whether two boxes share a point.
fn meet(a: &[Position; 2], b: &[Position; 2]) -> bool {
    (0..2).all(|axis| a[0][axis] <= b[1][axis] && b[0][axis] <= a[1][axis])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn clip(value: Value) -> ClipPolygon {
        ClipPolygon::from_geojson(&value).unwrap()
    }

    fn polygon(rings: Value) -> Value {
        json!({"type": "Polygon", "coordinates": rings})
    }

    /// Whether the clip covers a point: any part, by the even-odd rule.
    fn covers(clip: &ClipPolygon, lng: f64, lat: f64) -> bool {
        clip.parts().any(|rings| {
            let mut inside = false;
            for ring in &rings {
                for (at, [x1, y1]) in ring.iter().enumerate() {
                    let [x2, y2] = ring[(at + 1) % ring.len()];
                    if (*y1 > lat) != (y2 > lat) && lng < (x2 - x1) * (lat - y1) / (y2 - y1) + x1 {
                        inside = !inside;
                    }
                }
            }
            inside
        })
    }

    #[test]
    fn one_area_has_one_form_however_it_is_written() {
        let square = clip(polygon(json!([[
            [19.0, 49.0],
            [20.0, 49.0],
            [20.0, 50.0],
            [19.0, 50.0],
            [19.0, 49.0]
        ]])));
        for ring in [
            // Another start, the other way round, left open, with a repeated
            // position, and off by less than OSM's precision.
            json!([
                [20.0, 50.0],
                [19.0, 50.0],
                [19.0, 49.0],
                [20.0, 49.0],
                [20.0, 50.0]
            ]),
            json!([
                [19.0, 49.0],
                [19.0, 50.0],
                [20.0, 50.0],
                [20.0, 49.0],
                [19.0, 49.0]
            ]),
            json!([[20.0, 49.0], [20.0, 50.0], [19.0, 50.0], [19.0, 49.0]]),
            json!([
                [19.0, 49.0],
                [20.0, 49.0],
                [20.0, 49.0],
                [20.0, 50.0],
                [19.0, 50.0]
            ]),
            json!([
                [19.00000001, 49.0],
                [20.0, 48.99999999],
                [20.0, 50.0, 300.0],
                [19.0, 50.0]
            ]),
        ] {
            let same = clip(polygon(json!([ring])));
            assert_eq!(same, square, "{ring}");
            assert_eq!(same.hash(), square.hash());
        }
        let other = clip(polygon(json!([[
            [19.0, 49.0],
            [20.0, 49.0],
            [20.0, 50.0000001],
            [19.0, 50.0]
        ]])));
        assert_ne!(other.hash(), square.hash());
    }

    #[test]
    fn rings_that_pass_a_position_twice_have_one_form_too() {
        // Two triangles touching at the smallest position.
        let ring = [
            [0.0, 0.0],
            [1.0, 2.0],
            [2.0, 1.0],
            [0.0, 0.0],
            [3.0, 1.0],
            [3.0, 3.0],
        ];
        let expected = clip(polygon(json!([ring])));
        for turn in 0..ring.len() {
            let mut turned = ring;
            turned.rotate_left(turn);
            assert_eq!(clip(polygon(json!([turned]))), expected, "{turn}");
            turned.reverse();
            assert_eq!(clip(polygon(json!([turned]))), expected, "{turn} reversed");
        }
    }

    #[test]
    fn holes_islands_and_parts_keep_their_area() {
        let square = |west: f64, south: f64, size: f64| {
            json!([
                [west, south],
                [west + size, south],
                [west + size, south + size],
                [west, south + size],
                [west, south]
            ])
        };
        let multi = json!({"type": "MultiPolygon", "coordinates": [
            [square(0.0, 0.0, 10.0), square(2.0, 2.0, 6.0)],
            [square(4.0, 4.0, 2.0)],
            [square(20.0, 0.0, 1.0)],
        ]});
        let clip_multi = clip(multi);
        assert_eq!(clip_multi.parts().len(), 1);
        for (lng, inside) in [(1.0, true), (3.0, false), (5.0, true), (15.0, false)] {
            assert_eq!(covers(&clip_multi, lng, 5.0), inside, "{lng}");
        }
        assert!(covers(&clip_multi, 20.5, 0.5));

        // The same rings in another order.
        let turned = clip(json!({"type": "MultiPolygon", "coordinates": [
            [square(20.0, 0.0, 1.0)],
            [square(4.0, 4.0, 2.0)],
            [square(0.0, 0.0, 10.0), square(2.0, 2.0, 6.0)],
        ]}));
        assert_eq!(turned.hash(), clip_multi.hash());
    }

    #[test]
    fn features_that_overlap_are_joined_not_cut_out() {
        let square = |west: f64| {
            json!({"type": "Feature", "properties": {}, "geometry": polygon(json!([[
                [west, 0.0], [west + 10.0, 0.0], [west + 10.0, 10.0], [west, 10.0]
            ]]))})
        };
        let collection =
            |features: Vec<Value>| clip(json!({"type": "FeatureCollection", "features": features}));
        let both = collection(vec![square(0.0), square(5.0), square(50.0)]);
        assert_eq!(both.parts().len(), 2);
        for lng in [1.0, 7.0, 14.0, 55.0] {
            assert!(covers(&both, lng, 5.0), "{lng}");
        }
        assert!(!covers(&both, 20.0, 5.0));
        let turned = collection(vec![square(50.0), square(5.0), square(0.0)]);
        assert_eq!(turned.hash(), both.hash());
        // A feature given twice counts once.
        assert_eq!(
            collection(vec![square(0.0), square(0.0)]).hash(),
            clip(square(0.0)).hash()
        );
        // Features apart are the multipolygon of the same squares.
        let apart = collection(vec![square(50.0), square(0.0)]);
        assert_eq!(apart.parts().len(), 1);
    }

    #[test]
    fn what_is_no_area_is_refused() {
        for (value, reason) in [
            (
                json!({"type": "Point", "coordinates": [19.0, 50.0]}),
                "polygon",
            ),
            (
                json!({"type": "FeatureCollection", "features": []}),
                "no polygon",
            ),
            (
                json!({"type": "MultiPolygon", "coordinates": []}),
                "no polygon",
            ),
            (polygon(json!([])), "no polygon"),
            (polygon(json!([[[19.0, 50.0], [20.0, 50.0]]])), "three"),
            (
                polygon(json!([[[19.0, 50.0], [20.0, 50.0], [19.0, 50.0]]])),
                "no polygon",
            ),
            (
                polygon(json!([[[19.0, 95.0], [20.0, 50.0], [21.0, 51.0]]])),
                "degrees",
            ),
            (json!([1, 2]), "type"),
        ] {
            let error = ClipPolygon::from_geojson(&value).unwrap_err();
            assert!(error.contains(reason), "{value}: {error}");
        }
    }
}
