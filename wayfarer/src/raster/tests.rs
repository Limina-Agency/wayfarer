use wayfarer_package::{DirectionalAccess, RoadType};
use wayfarer_road_graph::{RoadGraph, RoadGraphBuilder, RoutableWay, enhance_road_graph};

use super::*;
use crate::{CancelToken, RouteRequest};

/// The latitude of the centres of 1″ cells in row 187,200 (just north of
/// 52° N): a street there runs through the cells' centres.
const STREET_LAT: f64 = 187_200.5 / 3_600.0;

/// A residential street east from 21° E along [`STREET_LAT`], about 1.4 km
/// long, in 20 ways.
fn street() -> RoadGraph {
    let mut builder = RoadGraphBuilder::new("raster");
    for k in 0..20 {
        let from = 21.0 + f64::from(k) * 0.001;
        builder.push_way(RoutableWay {
            osm_way_id: i64::from(k) + 1,
            points: vec![(STREET_LAT, from), (STREET_LAT, from + 0.001)],
            source_node_ids: vec![Some(100 + i64::from(k)), Some(101 + i64::from(k))],
            road_type: RoadType::Residential,
            directional_access: DirectionalAccess::Both,
            highway: Some("residential".into()),
            ..Default::default()
        });
    }
    let mut graph = builder.finish();
    enhance_road_graph(&mut graph);
    graph
}

fn west_end() -> GeoPoint {
    GeoPoint::new(STREET_LAT, 21.0)
}

fn east_end() -> GeoPoint {
    GeoPoint::new(STREET_LAT, 21.02)
}

/// 1″ cells over the street and 300 m either side.
fn grid() -> RasterGrid {
    RasterGrid::new([20.999, 51.997, 21.021, 52.003], 1.0)
}

fn request(facilities: Vec<GeoPoint>, minutes: f64) -> TravelTimeRasterRequest {
    TravelTimeRasterRequest::new(
        facilities.into_iter().map(RasterFacility::new).collect(),
        MobilityProfile::OnFoot,
        minutes * 60.0,
        grid(),
    )
}

fn run(
    engine: &RoutingEngine,
    request: TravelTimeRasterRequest,
) -> (RasterBuffer, TravelTimeRasterSummary) {
    let mut buffer = RasterBuffer::new();
    let summary = engine.travel_time_raster(request, &mut buffer).unwrap();
    (buffer, summary)
}

/// The cell whose centre is nearest `(lat, lng)`.
fn cell(layout: &RasterLayout, lat: f64, lng: f64) -> (u32, u32) {
    let deg = layout.cell_deg();
    (
        ((layout.north_deg() - lat) / deg).floor() as u32,
        ((lng - layout.west_deg()) / deg).floor() as u32,
    )
}

#[test]
fn requests_out_of_bounds_are_refused() {
    let engine = crate::test_support::engine(&street());
    let refused = |request: TravelTimeRasterRequest| {
        engine
            .travel_time_raster(request, &mut RasterBuffer::new())
            .unwrap_err()
            .to_string()
    };
    assert!(refused(request(vec![], 10.0)).contains("raster facilities"));
    assert!(refused(request(vec![west_end()], 0.0)).contains("max_time_s"));
    let mut bad = request(vec![west_end()], 10.0);
    bad.grid.cell_arc_seconds = 1.0 / 7.0;
    assert!(refused(bad).contains("1/120"));
    let mut bad = request(vec![west_end()], 10.0);
    bad.grid.bbox = [21.0, 52.0, 20.0, 53.0];
    assert!(refused(bad).contains("bbox"));
    let bad = request(vec![west_end()], 10.0).with_bands(vec![RasterBand::Time, RasterBand::Time]);
    assert!(refused(bad).contains("bands"));
    let bad = request(vec![west_end()], 10.0).with_max_cells(1_000);
    assert!(refused(bad).contains("raster cells"));
    let bad = request(vec![west_end()], 10.0).with_off_road(RasterOffRoadOptions {
        time_factor: Some(0.5),
        ..Default::default()
    });
    assert!(refused(bad).contains("off_road"));
    // A facility far from any road has no candidate.
    assert!(refused(request(vec![GeoPoint::new(53.0, 21.0)], 10.0)).contains("facility"));
}

#[test]
fn the_grid_moves_out_to_the_lattice() {
    let spec = grid_spec(&RasterGrid::new([21.0001, 51.9999, 21.0102, 52.0], 3.0)).unwrap();
    assert_eq!(spec.cell_ticks, 360);
    // 21.0001° is in the cell starting at 21°; 21.0102° in the one ending
    // at 21.0108° (3″ = 1/1200°).
    assert_eq!(spec.west_ticks, 21 * TICKS_PER_DEG);
    assert_eq!(spec.west_ticks + i64::from(spec.width) * 360, 25_213 * 360);
    // 52° is a cell edge and stays one.
    assert_eq!(spec.north_ticks, 52 * TICKS_PER_DEG);
    assert_eq!(spec.height, 1);
}

#[test]
fn times_start_small_on_the_road_and_grow_with_distance() {
    let engine = crate::test_support::engine(&street());
    let (buffer, summary) = run(&engine, request(vec![west_end()], 10.0));
    let layout = buffer.layout.as_ref().unwrap();
    assert_eq!(
        summary.cells,
        u64::from(layout.width) * u64::from(layout.height)
    );
    assert!(summary.reached_cells > 0 && summary.reached_cells < summary.cells);
    assert_eq!(summary.off_road.model, RasterOffRoadModel::StraightLine);
    let time = |lat: f64, lng: f64| {
        let (row, col) = cell(layout, lat, lng);
        buffer.value(row, col, 0)
    };
    // On the road, by the facility: under a minute.
    let start = time(STREET_LAT, 21.0003).unwrap();
    assert!(start < 1.0, "{start}");
    // Along the road and away from it, longer.
    let along = time(STREET_LAT, 21.005).unwrap();
    assert!(along > start);
    let off = time(STREET_LAT + 0.0009, 21.005).unwrap();
    assert!(off > along + 2.0, "{off} {along}");
    // Off the road the walk costs about 1.9 s/m (2 / 1.041 m/s), less
    // where it joins the road diagonally back towards the facility.
    let w = RASTER_DEFAULT_OFF_ROAD_FACTOR
        / (f64::from(wayfarer_costing::pace::DEFAULT_FLAT_SPEED_MM_S) / 1_000.0);
    let (row, col) = cell(layout, STREET_LAT + 100.0 / 111_194.9, 21.005);
    let h = (layout.centre(row, col).0 - STREET_LAT) * 111_194.9;
    let added_s = (buffer.value(row, col, 0).unwrap() - along) * 60.0;
    assert!(
        added_s <= h * w + 0.5 && added_s >= 0.8 * h * w,
        "{added_s} {h}"
    );
    // Beyond the cut-off: the far end of the street, and far off it.
    assert_eq!(time(STREET_LAT, 21.0195), None);
    assert_eq!(time(52.0029, 21.006), None);
}

#[test]
fn a_road_cell_reads_the_route_time_to_it() {
    let engine = crate::test_support::engine(&street());
    let (buffer, _) = run(&engine, request(vec![west_end()], 15.0));
    let layout = buffer.layout.as_ref().unwrap();
    for lng in [21.0021, 21.0064, 21.0117] {
        let (row, col) = cell(layout, STREET_LAT, lng);
        let (lat, centre_lng) = layout.centre(row, col);
        assert!((lat - STREET_LAT).abs() < 1e-9);
        let route = engine
            .route(RouteRequest::new(
                west_end(),
                GeoPoint::new(lat, centre_lng),
                MobilityProfile::OnFoot,
            ))
            .unwrap();
        let raster_s = buffer.value(row, col, 0).unwrap() * 60.0;
        assert!(
            (raster_s - route.duration_s).abs() < 0.5,
            "{lng}: raster {raster_s} s, route {} s",
            route.duration_s
        );
    }
}

#[test]
fn each_cell_is_allocated_to_its_nearer_facility() {
    let engine = crate::test_support::engine(&street());
    let request = TravelTimeRasterRequest::new(
        vec![
            RasterFacility::new(west_end()).with_id(7),
            RasterFacility::new(east_end()).with_id(9),
        ],
        MobilityProfile::OnFoot,
        20.0 * 60.0,
        grid(),
    )
    .with_bands(vec![
        RasterBand::Time,
        RasterBand::Facility,
        RasterBand::RoadDistance,
    ]);
    let (buffer, summary) = run(&engine, request);
    assert_eq!(summary.facilities.len(), 2);
    let layout = buffer.layout.as_ref().unwrap();
    assert_eq!(layout.sample_format, RasterSampleFormat::Float32);
    let at = |lat: f64, lng: f64, band: usize| {
        let (row, col) = cell(layout, lat, lng);
        buffer.value(row, col, band)
    };
    assert_eq!(at(STREET_LAT, 21.004, 1), Some(7.0));
    assert_eq!(at(STREET_LAT + 0.001, 21.016, 1), Some(9.0));
    // Road distance: zero on the street, the centre's distance off it.
    assert!(at(STREET_LAT, 21.004, 2).unwrap() < 0.01);
    let (row, col) = cell(layout, STREET_LAT + 0.001, 21.004);
    let expected = (layout.centre(row, col).0 - STREET_LAT) * 111_194.9;
    let distance = buffer.value(row, col, 2).unwrap();
    assert!((distance - expected).abs() < 0.5, "{distance} {expected}");
    // A facility band alone is UInt32.
    let request = TravelTimeRasterRequest::new(
        vec![
            RasterFacility::new(west_end()).with_id(7),
            RasterFacility::new(east_end()).with_id(9),
        ],
        MobilityProfile::OnFoot,
        20.0 * 60.0,
        grid(),
    )
    .with_bands(vec![RasterBand::Facility]);
    let (alone, _) = run(&engine, request);
    assert_eq!(
        alone.layout.as_ref().unwrap().sample_format,
        RasterSampleFormat::UInt32
    );
    let (row, col) = cell(layout, STREET_LAT, 21.004);
    assert_eq!(alone.value(row, col, 0), Some(7.0));
}

#[test]
fn rasters_are_the_same_every_run_and_reverse_mirrors_forward_on_two_way_roads() {
    let engine = crate::test_support::engine(&street());
    let (first, _) = run(&engine, request(vec![west_end()], 10.0));
    let (second, _) = run(&engine, request(vec![west_end()], 10.0));
    assert_eq!(first, second);
    let (reverse, _) = run(
        &engine,
        request(vec![west_end()], 10.0).with_direction(RouteIsochroneDirection::Reverse),
    );
    let layout = first.layout.as_ref().unwrap();
    let (row, col) = cell(layout, STREET_LAT + 0.0003, 21.006);
    let (f, r) = (
        first.value(row, col, 0).unwrap(),
        reverse.value(row, col, 0).unwrap(),
    );
    assert!((f - r).abs() < 0.05, "{f} {r}");
}

#[test]
fn a_cancelled_raster_stops() {
    let engine = crate::test_support::engine(&street());
    let token = CancelToken::new();
    token.cancel();
    let mut request = request(vec![west_end()], 10.0);
    request.options.cancellation = crate::RouteCancellation::default().with_token(token);
    let error = engine
        .travel_time_raster(request, &mut RasterBuffer::new())
        .unwrap_err();
    assert!(matches!(
        error,
        RasterError::Route(RouteError::Cancelled { .. })
    ));
}

#[test]
fn rows_stream_into_a_geotiff() {
    let engine = crate::test_support::engine(&street());
    let mut writer = GeoTiffWriter::new(std::io::Cursor::new(Vec::new()));
    let summary = engine
        .travel_time_raster(request(vec![west_end()], 10.0), &mut writer)
        .unwrap();
    let bytes = writer.into_inner().into_inner();
    let info =
        wayfarer_terrain_compiler::tiff::read_info(&mut std::io::Cursor::new(&bytes), "r.tif")
            .unwrap();
    assert_eq!((info.width, info.height), (summary.width, summary.height));
    assert_eq!(info.scale, Some([1.0 / 3_600.0, 1.0 / 3_600.0]));
    assert_eq!(
        info.tiepoint.map(|tie| [tie[2], tie[3]]),
        Some([summary.bbox[0], summary.bbox[3]])
    );
}

/// A flat meadow at 1″ over the street, on 3 × 3 blocks of the lattice,
/// with a river (impassable on foot) 5″ north of the street from 20.995° E to `fence` when
/// given.
#[cfg(feature = "terrain")]
fn meadow(fence: Option<f64>) -> crate::portals::TerrainPricer {
    use wayfarer_terrain::incident::{Incident, Settings};
    use wayfarer_terrain::lattice::{BLOCK, BLOCK_POSTS, BlockId, Spacing};
    use wayfarer_terrain::profile::Rules;
    use wayfarer_terrain::terrain::Terrain;
    let spacing = Spacing::new(120).unwrap();
    // The block holding the street's start.
    let (bi, bj) = (
        (STREET_LAT * 3_600.0) as i64 / BLOCK as i64,
        21 * 3_600 / BLOCK as i64,
    );
    let mut blocks = Vec::new();
    for di in -1..=1 {
        for dj in -1..=2 {
            blocks.push(BlockId {
                bi: (bi + di) as i32,
                bj: (bj + dj) as i32,
            });
        }
    }
    let n = blocks.len() * BLOCK_POSTS;
    let (dm, steep, cover, conf, mut lines) = (
        vec![2_000; n],
        vec![0; n],
        vec![3; n],
        vec![1; n],
        vec![0u16; n],
    );
    if let Some(fence) = fence {
        let row = (STREET_LAT * 3_600.0) as i64 + 5;
        for (k, block) in blocks.iter().enumerate() {
            for q in 0..BLOCK_POSTS {
                let (i, j) = (
                    block.i0() + (q / BLOCK) as i64,
                    block.j0() + (q % BLOCK) as i64,
                );
                let lng = j as f64 / 3_600.0;
                if i == row && (20.995..=fence).contains(&lng) {
                    lines[k * BLOCK_POSTS + q] = wayfarer_terrain::lines::RIVER;
                }
            }
        }
    }
    let terrain = Terrain::new(spacing, blocks, dm, steep, cover, conf, lines).unwrap();
    let mut incident = Incident::new(
        wayfarer_terrain::surface::NO_INCIDENT,
        &terrain,
        None,
        vec![Rules::walker_default(), Rules::vehicle()],
        Settings::default(),
    )
    .unwrap();
    incident.surface_at(1_795_510_800).unwrap();
    crate::portals::TerrainPricer::from_incident(&incident).unwrap()
}

#[cfg(feature = "terrain")]
#[test]
fn on_a_terrain_the_leg_is_priced_by_the_surface() {
    let engine = crate::test_support::engine(&street());
    let pricer = meadow(None);
    let mut buffer = RasterBuffer::new();
    let summary = engine
        .travel_time_raster_on_terrain(request(vec![west_end()], 10.0), &pricer, &mut buffer)
        .unwrap();
    assert_eq!(summary.off_road.model, RasterOffRoadModel::Terrain);
    assert!(summary.off_road.surface_hash.is_some());
    assert_eq!(summary.off_road.straight_line_cells, Some(0));
    let layout = buffer.layout.as_ref().unwrap();
    let time = |lat: f64, lng: f64| {
        let (row, col) = cell(layout, lat, lng);
        buffer.value(row, col, 0)
    };
    let on_road = time(STREET_LAT, 21.004).unwrap();
    let off = time(STREET_LAT + 0.0009, 21.004).unwrap();
    // The switch cost and the walk on the meadow.
    assert!(off > on_road + 0.5, "{on_road} {off}");
    // A meadow walk is faster than the straight line's default 0.52 m/s.
    let (flat, _) = run(&engine, request(vec![west_end()], 10.0));
    let (row, col) = cell(layout, STREET_LAT + 0.0009, 21.004);
    assert!(off < flat.value(row, col, 0).unwrap());
    // The same twice.
    let mut again = RasterBuffer::new();
    engine
        .travel_time_raster_on_terrain(request(vec![west_end()], 10.0), &pricer, &mut again)
        .unwrap();
    assert_eq!(buffer, again);
    // Behind a river the walk goes around it.
    let fenced = meadow(Some(21.006));
    let beyond = |pricer: &crate::portals::TerrainPricer| {
        let mut buffer = RasterBuffer::new();
        engine
            .travel_time_raster_on_terrain(request(vec![west_end()], 20.0), pricer, &mut buffer)
            .unwrap();
        let layout = buffer.layout.clone().unwrap();
        let (row, col) = cell(&layout, STREET_LAT + 8.0 / 3_600.0, 21.003);
        buffer.value(row, col, 0).unwrap()
    };
    let (open, behind) = (beyond(&pricer), beyond(&fenced));
    assert!(behind > open + 1.0, "{open} {behind}");
}
