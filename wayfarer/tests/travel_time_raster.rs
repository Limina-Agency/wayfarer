//! Travel-time rasters on Monaco (`fixtures/monaco.osm.pbf`) compiled to a
//! temporary package: times on and off the roads, the cut-off, the
//! allocation band, agreement with routes, and the GeoTIFF's georeferencing.

use std::path::Path;
use std::sync::OnceLock;

use wayfarer::raster::{
    GeoTiffWriter, RasterBand, RasterBuffer, RasterFacility, RasterGrid, RasterLayout,
    TICKS_PER_DEG, TravelTimeRasterRequest,
};
use wayfarer::{
    GeoPoint, MobilityProfile, RouteIsochroneContour, RouteIsochroneMetric, RouteIsochroneOrder,
    RouteIsochroneRequest, RoutingEngine, SnapRequest,
};
use wayfarer_compiler::{CancelToken, CompileRequest, compile};

/// The Monaco package, compiled once.
fn engine() -> &'static RoutingEngine {
    &monaco().1
}

fn monaco() -> &'static (tempfile::TempDir, RoutingEngine) {
    static ENGINE: OnceLock<(tempfile::TempDir, RoutingEngine)> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let output = dir.path().join("monaco.mrt");
        compile(
            &CompileRequest::new(&pbf, &output).country("MC"),
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        let engine = RoutingEngine::open(&output).unwrap();
        (dir, engine)
    })
}

const CASINO: GeoPoint = GeoPoint {
    lat: 43.7397,
    lng: 7.4275,
};
const FONTVIEILLE: GeoPoint = GeoPoint {
    lat: 43.7290,
    lng: 7.4160,
};

fn grid() -> RasterGrid {
    RasterGrid::new([7.410, 43.725, 7.440, 43.745], 1.0)
}

fn raster(request: TravelTimeRasterRequest) -> RasterBuffer {
    let mut buffer = RasterBuffer::new();
    engine().travel_time_raster(request, &mut buffer).unwrap();
    buffer
}

/// The cell holding `point`.
fn cell_of(layout: &RasterLayout, point: GeoPoint) -> (u32, u32) {
    let deg = layout.cell_deg();
    (
        ((layout.north_deg() - point.lat) / deg).floor() as u32,
        ((point.lng - layout.west_deg()) / deg).floor() as u32,
    )
}

/// Seconds per metre of the default straight-line leg.
fn walk_s_per_m() -> f64 {
    wayfarer::raster::RASTER_DEFAULT_OFF_ROAD_FACTOR
        / (f64::from(wayfarer::pace::DEFAULT_FLAT_SPEED_MM_S) / 1_000.0)
}

#[test]
fn times_grow_from_the_facility_and_stop_at_the_cut_off() {
    let buffer = raster(TravelTimeRasterRequest::new(
        vec![RasterFacility::new(CASINO)],
        MobilityProfile::OnFoot,
        10.0 * 60.0,
        grid(),
    ));
    let layout = buffer.layout.as_ref().unwrap();
    let at = |point: GeoPoint| {
        let (row, col) = cell_of(layout, point);
        buffer.value(row, col, 0)
    };
    let start = at(CASINO).unwrap();
    assert!(start < 1.5, "{start} min at the casino");
    // Rings around the casino: farther, longer on average.
    let ring_means = [(0.0, 150.0), (150.0, 300.0), (300.0, 450.0)].map(|(near, far)| {
        let (mut sum, mut count) = (0.0, 0);
        for row in 0..layout.height {
            for col in 0..layout.width {
                let (lat, lng) = layout.centre(row, col);
                let metres = GeoPoint::new(lat, lng).distance_to(CASINO);
                if (near..far).contains(&metres)
                    && let Some(minutes) = buffer.value(row, col, 0)
                {
                    sum += minutes;
                    count += 1;
                }
            }
        }
        assert!(count > 10);
        sum / f64::from(count)
    });
    assert!(
        start < ring_means[0] && ring_means[0] < ring_means[1] && ring_means[1] < ring_means[2],
        "{start} {ring_means:?}"
    );
    // Fontvieille is over 1.5 km away: beyond 10 minutes on foot.
    assert_eq!(at(FONTVIEILLE), None);
    let reached = (0..layout.height)
        .flat_map(|row| (0..layout.width).map(move |col| (row, col)))
        .filter(|&(row, col)| buffer.value(row, col, 0).is_some())
        .count();
    assert!(reached > 100 && reached < (layout.width * layout.height) as usize);
    // Every value is within the cut-off.
    assert!(
        (0..layout.height)
            .flat_map(|row| (0..layout.width).map(move |col| (row, col)))
            .filter_map(|(row, col)| buffer.value(row, col, 0))
            .all(|minutes| minutes <= 10.0 + 1e-4)
    );
}

/// Whether a fastest-time isochrone from the casino on foot reaches the
/// point at `fraction` along edge `edge` (or its opposing edge) within
/// `seconds`.
fn isochrone_reaches((edge, opposing, fraction): (u64, Option<u64>, f64), seconds: f64) -> bool {
    if seconds <= 0.0 {
        return false;
    }
    let mut request = RouteIsochroneRequest::new(
        CASINO,
        MobilityProfile::OnFoot,
        vec![RouteIsochroneContour {
            contour: seconds,
            metric: RouteIsochroneMetric::TimeSeconds,
        }],
    );
    request.order = RouteIsochroneOrder::Time;
    let bucket = &engine().isochrone(request).unwrap().buckets[0];
    let on = |id: u64, at: f64| {
        bucket.edge_ids.contains(&id)
            || bucket.boundary_fragments.iter().any(|fragment| {
                fragment.edge_id == id
                    && fragment.start_fraction.min(fragment.end_fraction) <= at + 1e-6
                    && at <= fragment.start_fraction.max(fragment.end_fraction) + 1e-6
            })
    };
    on(edge, fraction) || opposing.is_some_and(|opposing| on(opposing, 1.0 - fraction))
}

#[test]
fn a_road_cell_reads_the_isochrone_time_within_one_cells_walk() {
    let engine = engine();
    let buffer = raster(TravelTimeRasterRequest::new(
        vec![RasterFacility::new(CASINO)],
        MobilityProfile::OnFoot,
        20.0 * 60.0,
        grid(),
    ));
    let layout = buffer.layout.as_ref().unwrap();
    // Half a cell's diagonal, walked: the farthest a centre can be from a
    // road through its cell.
    let half_diagonal_m = 0.5 * (30.9f64 * 30.9 + 22.4 * 22.4).sqrt();
    let one_cell_s = half_diagonal_m * walk_s_per_m();
    let mut compared = 0;
    let mut within_one_cell = 0;
    for row in (0..layout.height).step_by(4) {
        for col in (0..layout.width).step_by(4) {
            let (lat, lng) = layout.centre(row, col);
            let centre = GeoPoint::new(lat, lng);
            let snapped = engine.snap(SnapRequest::new(centre, MobilityProfile::OnFoot));
            let Some(candidate) = snapped.candidates.first() else {
                continue;
            };
            // A road a walker may step onto (not a tunnel, bridge or
            // motorway), through the cell's centre.
            let walkable = engine
                .route_graph_view()
                .edge_by_id(candidate.edge_id)
                .is_some_and(|edge| wayfarer::portals::edge_allows_exit(&edge, true));
            if candidate.distance_m > 3.0 || !walkable {
                continue;
            }
            let Some(minutes) = buffer.value(row, col, 0) else {
                continue;
            };
            let raster_s = minutes * 60.0;
            // The fastest-time isochrone does not reach the road point
            // sooner than the raster's time less those metres: joining
            // there is one of the raster's choices.
            let point = (
                candidate.edge_id,
                candidate.opposing_edge_id,
                candidate.fraction_along_edge,
            );
            assert!(
                !isochrone_reaches(point, raster_s - 3.0 * walk_s_per_m() - 1.0),
                "({lat}, {lng}): raster {raster_s} s"
            );
            // It reaches it within one cell's walk of the raster's time,
            // unless the straight leg cuts across to a road the network
            // reaches only by a detour: Monaco's roads are stacked up the
            // hillside, and a straight leg ignores the walls between them
            // (30 of 34 sampled road cells are within one cell's walk).
            if isochrone_reaches(point, raster_s + one_cell_s) {
                within_one_cell += 1;
            }
            compared += 1;
        }
    }
    assert!(compared >= 20, "{compared} road cells compared");
    assert!(
        within_one_cell * 5 >= compared * 4,
        "{within_one_cell} of {compared} road cells within one cell's walk"
    );
}

#[test]
fn each_cell_goes_to_its_nearer_facility() {
    let buffer = raster(
        TravelTimeRasterRequest::new(
            vec![
                RasterFacility::new(CASINO).with_id(101),
                RasterFacility::new(FONTVIEILLE).with_id(202),
            ],
            MobilityProfile::OnFoot,
            30.0 * 60.0,
            grid(),
        )
        .with_bands(vec![RasterBand::Time, RasterBand::Facility]),
    );
    let layout = buffer.layout.as_ref().unwrap();
    let facility = |point: GeoPoint| {
        let (row, col) = cell_of(layout, point);
        buffer.value(row, col, 1)
    };
    assert_eq!(facility(CASINO), Some(101.0));
    assert_eq!(facility(GeoPoint::new(43.7385, 7.4260)), Some(101.0));
    assert_eq!(facility(FONTVIEILLE), Some(202.0));
    assert_eq!(facility(GeoPoint::new(43.7300, 7.4175)), Some(202.0));
    // Where both reach, the band names the faster one: the time equals the
    // single-facility raster of the facility it names.
    let alone = |point: GeoPoint| {
        raster(TravelTimeRasterRequest::new(
            vec![RasterFacility::new(point)],
            MobilityProfile::OnFoot,
            30.0 * 60.0,
            grid(),
        ))
    };
    let (casino, fontvieille) = (alone(CASINO), alone(FONTVIEILLE));
    let mut checked = 0;
    for row in (0..layout.height).step_by(5) {
        for col in (0..layout.width).step_by(5) {
            let (Some(time), Some(id)) = (buffer.value(row, col, 0), buffer.value(row, col, 1))
            else {
                continue;
            };
            let a = casino.value(row, col, 0).unwrap_or(f64::INFINITY);
            let b = fontvieille.value(row, col, 0).unwrap_or(f64::INFINITY);
            assert!((time - a.min(b)).abs() < 1e-3, "{time} {a} {b}");
            if a < b - 1e-3 {
                assert_eq!(id, 101.0);
            } else if b < a - 1e-3 {
                assert_eq!(id, 202.0);
            }
            checked += 1;
        }
    }
    assert!(checked > 100);
}

#[test]
fn the_geotiff_is_georeferenced_on_the_lattice() {
    use wayfarer_terrain_compiler::tiff::{read_chunk, read_info};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("casino.tif");
    let file = std::fs::File::create(&path).unwrap();
    let mut writer = GeoTiffWriter::new(std::io::BufWriter::new(file));
    let summary = engine()
        .travel_time_raster(
            TravelTimeRasterRequest::new(
                vec![RasterFacility::new(CASINO)],
                MobilityProfile::Wheeled,
                5.0 * 60.0,
                grid(),
            ),
            &mut writer,
        )
        .unwrap();
    drop(writer);
    let bytes = std::fs::read(&path).unwrap();
    let mut cursor = std::io::Cursor::new(&bytes);
    let info = read_info(&mut cursor, "casino.tif").unwrap();
    // 7.41° and 43.745° are 1″ cell edges: 26,676″ and 157,482″.
    let deg = |arcsec: i64| (arcsec * 120) as f64 / TICKS_PER_DEG as f64;
    assert_eq!(info.scale, Some([1.0 / 3_600.0, 1.0 / 3_600.0]));
    assert_eq!(info.tiepoint, Some([0.0, 0.0, deg(26_676), deg(157_482)]));
    assert_eq!(
        summary.bbox,
        [deg(26_676), deg(157_410), deg(26_784), deg(157_482)]
    );
    assert_eq!((info.width, info.height), (108, 72));
    assert_eq!((summary.width, summary.height), (108, 72));
    assert!(!info.has_transformation);
    assert_eq!(info.geo_key(1024), Some(2));
    assert_eq!(info.geo_key(1025), Some(1));
    assert_eq!(info.geo_key(2048), Some(4326));
    assert_eq!(info.geo_key(2054), Some(9102));
    assert_eq!(info.nodata, Some(-9_999.0));
    assert_eq!(info.compression, 8);
    let mut scratch = Vec::new();
    for chunk in 0..info.offsets.len() {
        read_chunk(&mut cursor, &info, "casino.tif", chunk, &mut scratch).unwrap();
    }
    // The same request, the same bytes.
    let mut again = GeoTiffWriter::new(std::io::Cursor::new(Vec::new()));
    engine()
        .travel_time_raster(
            TravelTimeRasterRequest::new(
                vec![RasterFacility::new(CASINO)],
                MobilityProfile::Wheeled,
                5.0 * 60.0,
                grid(),
            ),
            &mut again,
        )
        .unwrap();
    assert_eq!(again.into_inner().into_inner(), bytes);
}

#[test]
fn a_shape_reader_reads_what_the_package_does_in_any_order() {
    let path = monaco().0.path().join("monaco.mrt");
    let file = wayfarer_package::format::PackageFile::open(&path).unwrap();
    let sections = file.view();
    let mut roads: Vec<(u32, u32, u32)> = (0..file.counts().edge_count)
        .map(|edge| {
            let (source, target) = (sections.edge_source(edge), sections.edge_target(edge));
            let flags = sections.edge_flags(edge);
            let shared = sections.edge_shared_info[edge];
            if flags & wayfarer_package::format::EDGE_FLAG_SHAPE_REVERSED != 0 {
                (shared, target, source)
            } else {
                (shared, source, target)
            }
        })
        .collect();
    let check = |roads: &[(u32, u32, u32)]| {
        let mut reader = wayfarer_package::format::ShapeReader::new(&sections);
        let (mut read, mut expected) = (Vec::new(), Vec::new());
        for (shared, from, to) in roads {
            reader.shared_shape(*shared, *from, *to, &mut read);
            sections.shared_shape(*shared, *from, *to, &mut expected);
            assert!(expected.len() >= 2);
            assert_eq!(read, expected, "shared info {shared}");
        }
    };
    // By edge, by shared info up and down, and with gaps.
    check(&roads);
    roads.sort_unstable();
    check(&roads);
    for step in [2, 3, 5, 15, 16, 17, 40] {
        check(&roads.iter().step_by(step).copied().collect::<Vec<_>>());
    }
    roads.reverse();
    check(&roads);
}
