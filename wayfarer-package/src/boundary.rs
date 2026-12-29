//! A region's nominal border, a GeoJSON polygon or multipolygon, and what a
//! container compile asks of it: which side of it a node lies on, and
//! whether it lies within a band of a given width around it.
//!
//! A point's distance to the border is measured on the equirectangular
//! projection at the point's own latitude (1 m of latitude is 1/110,574
//! degree, 1 m of longitude that over the cosine there), so it doesn't
//! depend on the rest of the polygon: two containers that share a stretch
//! of border put the same nodes in its band. Sides are taken in degrees,
//! where the border's segments are straight. A grid indexes the segments,
//! scaled with the smallest cosine over the border's latitudes (so a grid
//! distance never exceeds the true one) and with cells at least as wide as
//! the band: a point's side is that of its cell's centre (one ray cast per
//! cell) flipped by every segment crossing the line between them, and its
//! distance to the border only looks at the segments of its cell and its
//! eight neighbours.

/// Metres per degree of latitude (the projection's scale).
const M_PER_DEG_LAT: f64 = 110_574.0;

/// A polygon or multipolygon border, indexed for side and band queries.
#[derive(Debug, Clone)]
pub struct Boundary {
    /// Segments in grid metres: (x0, y0, x1, y1).
    segments: Vec<[f64; 4]>,
    /// The same segments in degrees: (lat0, lng0, lat1, lng1).
    degrees: Vec<[f64; 4]>,
    /// Grid metres per degree of longitude (the smallest over the border).
    m_per_deg_lng: f64,
    /// Grid origin (projected metres), cell size and dimensions.
    origin: (f64, f64),
    cell: f64,
    columns: usize,
    rows: usize,
    /// Per cell, the segments whose bounding box touches it (CSR).
    cell_start: Vec<u32>,
    cell_segments: Vec<u32>,
    /// Per cell, whether its centre is inside.
    centre_inside: Vec<bool>,
    /// Per grid row, the segments whose y-range touches it (CSR).
    row_start: Vec<u32>,
    row_segments: Vec<u32>,
    /// The canonical bytes' hash ([`Self::hash`]).
    hash: [u8; 32],
}

impl Boundary {
    /// The border of a GeoJSON geometry, feature or feature collection
    /// holding polygons and multipolygons (positions `[lng, lat]`), indexed
    /// with cells of at least `cell_m` metres (the band width a container
    /// compile asks about).
    pub fn from_geojson(value: &serde_json::Value, cell_m: f64) -> Result<Self, String> {
        let mut rings = Vec::new();
        collect_rings(value, &mut rings)?;
        if rings.is_empty() {
            return Err("the boundary holds no polygon".into());
        }
        Ok(Self::from_rings(&rings, cell_m))
    }

    /// The border of closed rings of `(lat, lng)` positions (the even-odd
    /// rule decides inside, so holes and islands need no orientation).
    pub fn from_rings(rings: &[Vec<(f64, f64)>], cell_m: f64) -> Self {
        let (mut min_lat, mut max_lat) = (f64::INFINITY, f64::NEG_INFINITY);
        for ring in rings {
            for (lat, _) in ring {
                min_lat = min_lat.min(*lat);
                max_lat = max_lat.max(*lat);
            }
        }
        // Half a degree of margin for points just past the border's extreme
        // latitudes, and never below the cosine of 89°.
        let widest = (min_lat.abs().max(max_lat.abs()) + 0.5).min(89.0);
        let m_per_deg_lng = M_PER_DEG_LAT * crate::math::cos(widest.to_radians());
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"wayfarer boundary\0");
        let mut degrees: Vec<[f64; 4]> = Vec::new();
        for ring in rings {
            hasher.update(&(ring.len() as u64).to_le_bytes());
            for (lat, lng) in ring {
                hasher.update(&lat.to_le_bytes());
                hasher.update(&lng.to_le_bytes());
            }
            for pair in ring.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if a != b {
                    degrees.push([a.0, a.1, b.0, b.1]);
                }
            }
            // Close the ring if its last position isn't its first.
            if let (Some(first), Some(last)) = (ring.first(), ring.last())
                && first != last
            {
                degrees.push([last.0, last.1, first.0, first.1]);
            }
        }
        let segments: Vec<[f64; 4]> = degrees
            .iter()
            .map(|d| {
                [
                    d[1] * m_per_deg_lng,
                    d[0] * M_PER_DEG_LAT,
                    d[3] * m_per_deg_lng,
                    d[2] * M_PER_DEG_LAT,
                ]
            })
            .collect();
        let (mut x0, mut y0, mut x1, mut y1) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for s in &segments {
            x0 = x0.min(s[0].min(s[2]));
            x1 = x1.max(s[0].max(s[2]));
            y0 = y0.min(s[1].min(s[3]));
            y1 = y1.max(s[1].max(s[3]));
        }
        // Cells at least `cell_m` wide, at most about 4 M of them.
        let span = (x1 - x0).max(y1 - y0).max(1.0);
        let cell = cell_m.max(span / 2048.0).max(1.0);
        // One cell of margin all round, so points just outside index too.
        let origin = (x0 - cell, y0 - cell);
        let columns = ((x1 - x0) / cell).ceil() as usize + 3;
        let rows = ((y1 - y0) / cell).ceil() as usize + 3;
        let cell_of = |x: f64, y: f64| {
            (
                (((x - origin.0) / cell).floor().max(0.0) as usize).min(columns - 1),
                (((y - origin.1) / cell).floor().max(0.0) as usize).min(rows - 1),
            )
        };
        let mut cell_lists: Vec<(u32, u32)> = Vec::new();
        let mut row_lists: Vec<(u32, u32)> = Vec::new();
        for (index, s) in segments.iter().enumerate() {
            let (c0, r0) = cell_of(s[0].min(s[2]), s[1].min(s[3]));
            let (c1, r1) = cell_of(s[0].max(s[2]), s[1].max(s[3]));
            for row in r0..=r1 {
                row_lists.push((row as u32, index as u32));
                for column in c0..=c1 {
                    cell_lists.push(((row * columns + column) as u32, index as u32));
                }
            }
        }
        let csr = |mut lists: Vec<(u32, u32)>, count: usize| {
            lists.sort_unstable();
            let mut start = vec![0u32; count + 1];
            for (key, _) in &lists {
                start[*key as usize + 1] += 1;
            }
            for i in 0..count {
                start[i + 1] += start[i];
            }
            (start, lists.into_iter().map(|(_, s)| s).collect::<Vec<_>>())
        };
        let (cell_start, cell_segments) = csr(cell_lists, rows * columns);
        let (row_start, row_segments) = csr(row_lists, rows);
        let mut boundary = Self {
            segments,
            degrees,
            m_per_deg_lng,
            origin,
            cell,
            columns,
            rows,
            cell_start,
            cell_segments,
            centre_inside: Vec::new(),
            row_start,
            row_segments,
            hash: *hasher.finalize().as_bytes(),
        };
        boundary.centre_inside = (0..rows * columns)
            .map(|index| {
                let (x, y) = boundary.centre(index);
                boundary.ray_cast(x, y)
            })
            .collect();
        boundary
    }

    /// A hash of the rings as given (positions as f64 bytes, in order),
    /// for [`crate::format::RegionInfo::boundary_hash`].
    pub fn hash(&self) -> [u8; 32] {
        self.hash
    }

    /// Whether the point is inside the border (even-odd rule).
    pub fn contains(&self, lat: f64, lng: f64) -> bool {
        let (x, y) = self.project(lat, lng);
        let Some(index) = self.cell_index(x, y) else {
            return false;
        };
        let (cx, cy) = self.centre(index);
        let mut inside = self.centre_inside[index];
        for s in self.cell_list(index) {
            if crosses(x, y, cx, cy, &self.segments[*s as usize]) {
                inside = !inside;
            }
        }
        inside
    }

    /// Whether the point is within `band_m` metres of the border (at most
    /// the cell size the border was indexed with).
    pub fn within(&self, lat: f64, lng: f64, band_m: f64) -> bool {
        let (x, y) = self.project(lat, lng);
        let column = ((x - self.origin.0) / self.cell).floor();
        let row = ((y - self.origin.1) / self.cell).floor();
        if column < -1.0 || row < -1.0 || column > self.columns as f64 || row > self.rows as f64 {
            return false;
        }
        let band2 = band_m * band_m;
        // Metres per degree of longitude at the point itself.
        let local = M_PER_DEG_LAT * crate::math::cos(lat.to_radians());
        for dr in -1i64..=1 {
            for dc in -1i64..=1 {
                let (r, c) = (row as i64 + dr, column as i64 + dc);
                if r < 0 || c < 0 || r >= self.rows as i64 || c >= self.columns as i64 {
                    continue;
                }
                let index = r as usize * self.columns + c as usize;
                for s in self.cell_list(index) {
                    let [lat0, lng0, lat1, lng1] = self.degrees[*s as usize];
                    let segment = [
                        (lng0 - lng) * local,
                        (lat0 - lat) * M_PER_DEG_LAT,
                        (lng1 - lng) * local,
                        (lat1 - lat) * M_PER_DEG_LAT,
                    ];
                    if distance2(0.0, 0.0, &segment) <= band2 {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// The width of the index's cells in metres (bands up to it are exact).
    pub fn cell_m(&self) -> f64 {
        self.cell
    }

    fn project(&self, lat: f64, lng: f64) -> (f64, f64) {
        (lng * self.m_per_deg_lng, lat * M_PER_DEG_LAT)
    }

    fn cell_index(&self, x: f64, y: f64) -> Option<usize> {
        let column = ((x - self.origin.0) / self.cell).floor();
        let row = ((y - self.origin.1) / self.cell).floor();
        (column >= 0.0 && row >= 0.0 && column < self.columns as f64 && row < self.rows as f64)
            .then(|| row as usize * self.columns + column as usize)
    }

    fn centre(&self, index: usize) -> (f64, f64) {
        let (row, column) = (index / self.columns, index % self.columns);
        (
            self.origin.0 + (column as f64 + 0.5) * self.cell,
            self.origin.1 + (row as f64 + 0.5) * self.cell,
        )
    }

    fn cell_list(&self, index: usize) -> &[u32] {
        &self.cell_segments[self.cell_start[index] as usize..self.cell_start[index + 1] as usize]
    }

    /// Even-odd ray cast towards +x over the segments of the point's row.
    fn ray_cast(&self, x: f64, y: f64) -> bool {
        let row = ((y - self.origin.1) / self.cell).floor();
        if row < 0.0 || row >= self.rows as f64 {
            return false;
        }
        let row = row as usize;
        let mut inside = false;
        for s in &self.row_segments[self.row_start[row] as usize..self.row_start[row + 1] as usize]
        {
            let [x0, y0, x1, y1] = self.segments[*s as usize];
            if (y0 > y) != (y1 > y) {
                let at = x0 + (y - y0) / (y1 - y0) * (x1 - x0);
                if at > x {
                    inside = !inside;
                }
            }
        }
        inside
    }
}

/// Whether segment `s` crosses the segment from (ax, ay) to (bx, by), with
/// the half-open rule on its ends so a crossing through a vertex counts
/// once.
fn crosses(ax: f64, ay: f64, bx: f64, by: f64, s: &[f64; 4]) -> bool {
    let [x0, y0, x1, y1] = *s;
    let side = |px: f64, py: f64| (bx - ax) * (py - ay) - (by - ay) * (px - ax);
    let (d0, d1) = (side(x0, y0), side(x1, y1));
    if (d0 > 0.0) == (d1 > 0.0) {
        return false;
    }
    let other = |px: f64, py: f64| (x1 - x0) * (py - y0) - (y1 - y0) * (px - x0);
    let (e0, e1) = (other(ax, ay), other(bx, by));
    (e0 > 0.0) != (e1 > 0.0)
}

/// Squared distance from (x, y) to segment `s`.
fn distance2(x: f64, y: f64, s: &[f64; 4]) -> f64 {
    let [x0, y0, x1, y1] = *s;
    let (dx, dy) = (x1 - x0, y1 - y0);
    let length2 = dx * dx + dy * dy;
    let t = if length2 == 0.0 {
        0.0
    } else {
        (((x - x0) * dx + (y - y0) * dy) / length2).clamp(0.0, 1.0)
    };
    let (px, py) = (x0 + t * dx - x, y0 + t * dy - y);
    px * px + py * py
}

/// A closed or open ring of `(lat, lng)` positions in degrees.
type Ring = Vec<(f64, f64)>;

/// The rings of a GeoJSON value as `(lat, lng)` positions.
fn collect_rings(value: &serde_json::Value, rings: &mut Vec<Ring>) -> Result<(), String> {
    rings.extend(geometry_rings(value)?.into_iter().flatten());
    Ok(())
}

/// The rings of each polygon or multipolygon geometry in a GeoJSON value.
pub(crate) fn geometry_rings(value: &serde_json::Value) -> Result<Vec<Vec<Ring>>, String> {
    let mut geometries = Vec::new();
    collect_geometries(value, &mut geometries)?;
    Ok(geometries)
}

fn collect_geometries(
    value: &serde_json::Value,
    geometries: &mut Vec<Vec<Ring>>,
) -> Result<(), String> {
    let kind = value
        .get("type")
        .and_then(serde_json::Value::as_str)
        .ok_or("a GeoJSON object needs a type")?;
    let ring = |value: &serde_json::Value| -> Result<Ring, String> {
        value
            .as_array()
            .ok_or("a ring is an array of positions")?
            .iter()
            .map(|position| {
                let pair = position.as_array().filter(|p| p.len() >= 2);
                let number = |at: usize| pair.and_then(|p| p[at].as_f64());
                match (number(0), number(1)) {
                    (Some(lng), Some(lat)) if lat.abs() <= 90.0 && lng.abs() <= 180.0 => {
                        Ok((lat, lng))
                    }
                    _ => Err("a position is [lng, lat] in degrees".to_string()),
                }
            })
            .collect()
    };
    let polygon = |value: &serde_json::Value, rings: &mut Vec<Ring>| -> Result<(), String> {
        for r in value.as_array().ok_or("a polygon is an array of rings")? {
            let r = ring(r)?;
            if r.len() < 3 {
                return Err("a ring needs at least three positions".into());
            }
            rings.push(r);
        }
        Ok(())
    };
    match kind {
        "Polygon" => {
            let mut rings = Vec::new();
            polygon(&value["coordinates"], &mut rings)?;
            geometries.push(rings);
            Ok(())
        }
        "MultiPolygon" => {
            let mut rings = Vec::new();
            for p in value["coordinates"]
                .as_array()
                .ok_or("a multipolygon is an array of polygons")?
            {
                polygon(p, &mut rings)?;
            }
            geometries.push(rings);
            Ok(())
        }
        "Feature" => collect_geometries(&value["geometry"], geometries),
        "FeatureCollection" => {
            for feature in value["features"]
                .as_array()
                .ok_or("a feature collection has features")?
            {
                collect_geometries(feature, geometries)?;
            }
            Ok(())
        }
        "GeometryCollection" => {
            for geometry in value["geometries"]
                .as_array()
                .ok_or("a geometry collection has geometries")?
            {
                collect_geometries(geometry, geometries)?;
            }
            Ok(())
        }
        other => Err(format!(
            "a boundary is a polygon or multipolygon, not {other}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(lat: f64, lng: f64, size: f64) -> Vec<(f64, f64)> {
        vec![
            (lat, lng),
            (lat, lng + size),
            (lat + size, lng + size),
            (lat + size, lng),
            (lat, lng),
        ]
    }

    #[test]
    fn sides_and_bands_of_a_square_with_a_hole() {
        let rings = [square(50.0, 19.0, 1.0), square(50.4, 19.4, 0.2)];
        let boundary = Boundary::from_rings(&rings, 5_000.0);
        assert!(boundary.contains(50.1, 19.1));
        assert!(!boundary.contains(50.5, 19.5), "in the hole");
        assert!(!boundary.contains(49.9, 19.5));
        assert!(!boundary.contains(52.0, 25.0), "far outside the grid");
        // 0.02° of latitude is about 2.2 km.
        assert!(boundary.within(50.02, 19.5, 5_000.0));
        assert!(boundary.within(49.98, 19.5, 5_000.0));
        assert!(!boundary.within(50.1, 19.5, 5_000.0));
        assert!(boundary.within(50.39, 19.5, 2_000.0), "near the hole");
        assert!(!boundary.within(50.39, 19.5, 1_000.0));
        // Many points against the plain even-odd rule.
        for i in 0..400 {
            let lat = 49.8 + (i as f64) * 0.0035;
            for j in 0..40 {
                let lng = 18.8 + (j as f64) * 0.0351;
                let expected = rings.iter().filter(|r| ring_contains(r, lat, lng)).count() % 2 == 1;
                assert_eq!(boundary.contains(lat, lng), expected, "{lat} {lng}");
            }
        }
        assert_ne!(
            boundary.hash(),
            Boundary::from_rings(&rings[..1], 5_000.0).hash()
        );
    }

    #[test]
    fn neighbours_sharing_a_border_agree_on_its_band() {
        // A small square east of 19° E and a tall strip west of it, sharing
        // the meridian between 49° and 51° N.
        let east = Boundary::from_rings(&[square(49.0, 19.0, 2.0)], 5_000.0);
        let west = Boundary::from_rings(
            &[vec![(35.0, 10.0), (35.0, 19.0), (70.0, 19.0), (70.0, 10.0)]],
            5_000.0,
        );
        // 1 m of longitude at 50° N.
        let degree = 1.0 / (M_PER_DEG_LAT * crate::math::cos(50f64.to_radians()));
        for (metres, inside) in [
            (4_990.0, true),
            (5_010.0, false),
            (-4_990.0, true),
            (-5_010.0, false),
        ] {
            let lng = 19.0 + metres * degree;
            assert_eq!(east.within(50.0, lng, 5_000.0), inside, "east {metres}");
            assert_eq!(west.within(50.0, lng, 5_000.0), inside, "west {metres}");
        }
        for i in 0..2_000 {
            let lat = 49.2 + (i as f64) * 0.0008;
            let lng = 18.900_05 + ((i * 7919) % 2_000) as f64 * 0.0001;
            assert_eq!(
                east.within(lat, lng, 5_000.0),
                west.within(lat, lng, 5_000.0),
                "{lat} {lng}"
            );
            assert_ne!(
                east.contains(lat, lng),
                west.contains(lat, lng),
                "{lat} {lng}"
            );
        }
    }

    fn ring_contains(ring: &[(f64, f64)], lat: f64, lng: f64) -> bool {
        let mut inside = false;
        for pair in ring.windows(2) {
            let ((a_lat, a_lng), (b_lat, b_lng)) = (pair[0], pair[1]);
            if (a_lat > lat) != (b_lat > lat)
                && lng < a_lng + (lat - a_lat) / (b_lat - a_lat) * (b_lng - a_lng)
            {
                inside = !inside;
            }
        }
        inside
    }

    #[test]
    fn geojson_polygons_and_features() {
        let polygon = serde_json::json!({
            "type": "Feature",
            "geometry": {"type": "MultiPolygon", "coordinates": [[[[19.0, 50.0], [20.0, 50.0], [20.0, 51.0], [19.0, 50.0]]]]},
        });
        let boundary = Boundary::from_geojson(&polygon, 1_000.0).unwrap();
        assert!(boundary.contains(50.2, 19.8));
        assert!(!boundary.contains(50.8, 19.2));
        let point = serde_json::json!({"type": "Point", "coordinates": [19.0, 50.0]});
        assert!(Boundary::from_geojson(&point, 1_000.0).is_err());
        let bad = serde_json::json!({"type": "Polygon", "coordinates": [[[19.0, 95.0], [20.0, 50.0], [20.0, 51.0]]]});
        assert!(Boundary::from_geojson(&bad, 1_000.0).is_err());
    }
}
