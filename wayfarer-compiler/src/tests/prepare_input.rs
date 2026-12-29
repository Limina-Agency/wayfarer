//! Compiles with a clip polygon and from several extracts.

use super::embedding::{compile_collecting, monaco_request, tree};
use super::*;
use osm_pbf_ingest::blob_index::PbfHeaderBounds;
use osm_pbf_ingest::extract::{ExtractOptions, Region, extract_pbf};
use std::sync::atomic::{AtomicUsize, Ordering};
use wayfarer_package::format::{PackageFile, PackageFormat, RegionInfo, cut_rule};

const DAY: i64 = 24 * 60 * 60;

/// Rewrites `pbf`'s header with a data date and optional features.
fn set_header(pbf: &Path, timestamp: Option<i64>, features: &[&str]) {
    let mut header = Vec::new();
    protobuf_bytes(4, b"OsmSchema-V0.6", &mut header);
    let mut file = Vec::new();
    pbf_blob("OSMHeader", &header, &mut file);
    let plain = file.len();
    for feature in features {
        protobuf_bytes(5, feature.as_bytes(), &mut header);
    }
    if let Some(timestamp) = timestamp {
        protobuf_uint(32, timestamp as u64, &mut header);
    }
    file.clear();
    pbf_blob("OSMHeader", &header, &mut file);
    file.extend_from_slice(&std::fs::read(pbf).unwrap()[plain..]);
    std::fs::write(pbf, file).unwrap();
}

fn write_geojson(path: &Path, rings: &[&[[f64; 2]]]) -> PathBuf {
    let polygon = serde_json::json!({"type": "Polygon", "coordinates": rings});
    std::fs::write(path, polygon.to_string()).unwrap();
    path.to_path_buf()
}

/// A box's ring of `[lng, lat]`.
fn square(west: f64, south: f64, east: f64, north: f64) -> [[f64; 2]; 5] {
    [
        [west, south],
        [east, south],
        [east, north],
        [west, north],
        [west, south],
    ]
}

/// A compile of `inputs` into `dir/<name>.mrt`.
fn request(dir: &Path, name: &str, inputs: &[&Path]) -> CompileRequest {
    CompileRequest::new(inputs[0], dir.join(format!("{name}.mrt")))
        .additional_inputs(&inputs[1..])
        .graph_id("prepared")
        .threads(2)
}

fn compile_ok(request: &CompileRequest) -> (CompileResult, Vec<u8>) {
    let result = compile(request, &CancelToken::new(), |_| {}).unwrap();
    let bytes = std::fs::read(&request.output).unwrap();
    (result, bytes)
}

fn compile_error(request: &CompileRequest) -> CompileError {
    let error = compile(request, &CancelToken::new(), |_| {}).unwrap_err();
    assert!(!request.output.exists());
    error
}

fn region(bytes: &[u8]) -> RegionInfo {
    *PackageFile::from_bytes(bytes)
        .unwrap()
        .region_info()
        .unwrap()
}

/// The OSM node ids of a package's nodes.
fn node_ids(bytes: &[u8]) -> std::collections::BTreeSet<i64> {
    let package = PackageFile::from_bytes(bytes).unwrap();
    let view = package.view();
    (0..package.counts().node_count as u32)
        .filter_map(|node| view.osm_node_id(node))
        .collect()
}

/// Monaco's extract and its two halves, which overlap, all with one date.
fn monaco_halves(dir: &Path) -> [PathBuf; 3] {
    let whole = monaco_request(dir).input;
    let half = |name: &str, west: f64, east: f64| {
        let path = dir.join(name);
        let bounds = PbfHeaderBounds {
            west,
            south: 43.0,
            east,
            north: 44.0,
        };
        let options = ExtractOptions::new().region(Region::Bounds(bounds));
        extract_pbf(&whole, &path, &options, |_| {}, || false).unwrap();
        path
    };
    let halves = [
        half("west.osm.pbf", 7.0, 7.424),
        half("east.osm.pbf", 7.42, 8.0),
    ];
    let [west, east] = halves;
    [whole, west, east]
}

#[test]
fn halves_compile_to_the_bytes_of_the_whole_in_either_order() {
    let dir = tempfile::tempdir().unwrap();
    let [whole, west, east] = monaco_halves(dir.path());
    let (_, expected) = compile_ok(&request(dir.path(), "whole", &[&whole]));
    let (west_only, _) = compile_ok(&request(dir.path(), "west", &[&west]));
    for (name, inputs) in [("we", [&*west, &*east]), ("ew", [&*east, &*west])] {
        let (result, bytes) = compile_ok(&request(dir.path(), name, &inputs));
        assert!(result.node_count > west_only.node_count);
        assert!(bytes == expected, "{name}");
    }
}

#[test]
fn a_clip_around_everything_changes_only_the_region_info() {
    let dir = tempfile::tempdir().unwrap();
    let [whole, west, east] = monaco_halves(dir.path());
    let clip = write_geojson(
        &dir.path().join("all.geojson"),
        &[&square(7.0, 43.0, 8.0, 44.0)],
    );
    let (whole_result, plain) = compile_ok(&request(dir.path(), "whole", &[&whole]));
    let (result, clipped) = compile_ok(&request(dir.path(), "clip", &[&whole]).clip(&clip));
    assert_eq!(result.byte_len, whole_result.byte_len);
    assert_eq!(result.input_warnings, Vec::<String>::new());
    // What was compiled is part of a package's identity.
    assert_ne!(result.dataset_hash, whole_result.dataset_hash);
    let (before, after) = (region(&plain), region(&clipped));
    assert_eq!(before, RegionInfo::stand_alone(before.extent_e7));
    assert_ne!(after.boundary_hash, [0; 32]);
    assert_eq!(after, before.clipped_to(after.boundary_hash));
    assert_eq!(after.cut_rule, cut_rule::POLYGON);
    let without_region = |bytes: &[u8], region: RegionInfo| {
        let region = region.to_bytes();
        let start = bytes
            .windows(region.len())
            .position(|window| window == region)
            .unwrap();
        let mut rest = bytes.to_vec();
        rest[start..start + region.len()].fill(0);
        rest
    };
    let differing = without_region(&plain, before)
        .iter()
        .zip(&without_region(&clipped, after))
        .filter(|(a, b)| a != b)
        .count();
    // The checksums: the section's, the identity's and the file's.
    assert!(differing <= 96, "{differing} bytes differ");

    // Clipped and joined at once, and the polygon written another way.
    let mut ring = square(7.0, 43.0, 8.0, 44.0);
    ring.reverse();
    let clip = write_geojson(&dir.path().join("reversed.geojson"), &[&ring[1..]]);
    let (_, joined) = compile_ok(&request(dir.path(), "joined", &[&east, &west]).clip(clip));
    assert!(joined == clipped);

    // Format 2 has no region info to record it in.
    let mut old = request(dir.path(), "old", &[&whole]).clip(dir.path().join("all.geojson"));
    old.package_format = PackageFormat::V2;
    let (_, old_clipped) = compile_ok(&old);
    old.clip = None;
    assert!(compile_ok(&old).1 == old_clipped);
}

const PATH: FixtureTags<'static> = &[("highway", "path")];
const FERRY: FixtureTags<'static> = &[("route", "ferry")];

/// Roads around the box 21.0 to 21.1 E, 52.0 to 52.1 N.
fn write_edge_cases(path: &Path) {
    write_osm_pbf(
        path,
        &[
            // Inside.
            (1, 52.01, 21.01),
            (2, 52.02, 21.02),
            // From inside to far outside.
            (3, 52.03, 21.05),
            (4, 52.03, 21.3),
            (5, 52.03, 21.5),
            // Across, with no node inside.
            (6, 51.9, 21.08),
            (7, 52.2, 21.08),
            // Outside, joined to the one that leaves.
            (8, 52.04, 21.5),
            // A path in the hole, and one from the hole to the rest.
            (9, 52.06, 21.05),
            (10, 52.065, 21.05),
            (11, 52.09, 21.05),
            // A second part's.
            (12, 53.01, 21.01),
            (13, 53.02, 21.01),
        ],
        &[
            FixtureWay {
                id: 1,
                nodes: &[1, 2],
                tags: RESIDENTIAL,
            },
            FixtureWay {
                id: 2,
                nodes: &[3, 4, 5],
                tags: PATH,
            },
            FixtureWay {
                id: 3,
                nodes: &[6, 7],
                tags: FERRY,
            },
            FixtureWay {
                id: 4,
                nodes: &[5, 8],
                tags: RESIDENTIAL,
            },
            FixtureWay {
                id: 5,
                nodes: &[9, 10],
                tags: PATH,
            },
            FixtureWay {
                id: 6,
                nodes: &[10, 11],
                tags: PATH,
            },
            FixtureWay {
                id: 7,
                nodes: &[12, 13],
                tags: PATH,
            },
        ],
        &[],
    );
}

#[test]
fn roads_with_a_node_inside_are_kept_whole_and_others_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("edges.osm.pbf");
    write_edge_cases(&input);
    let area = square(21.0, 52.0, 21.1, 52.1);
    let hole = square(21.04, 52.055, 21.06, 52.07);
    let nodes = |name: &str, clip: serde_json::Value| {
        let path = dir.path().join(format!("{name}.geojson"));
        std::fs::write(&path, clip.to_string()).unwrap();
        node_ids(&compile_ok(&request(dir.path(), name, &[&input]).clip(path)).1)
    };
    let polygon =
        |rings: &[[[f64; 2]; 5]]| serde_json::json!({"type": "Polygon", "coordinates": rings});
    let plain = nodes("plain", polygon(&[area]));
    // Node 4 is no junction, so it isn't a node of the package.
    assert_eq!(Vec::from_iter(plain), [1, 2, 3, 5, 9, 10, 11]);
    // Way 5 lies in the hole; way 6 leaves it, and is kept whole.
    let with_hole = nodes("hole", polygon(&[area, hole]));
    assert_eq!(Vec::from_iter(with_hole), [1, 2, 3, 5, 10, 11]);
    let second = square(21.0, 53.0, 21.1, 53.1);
    let parts = nodes(
        "parts",
        serde_json::json!({"type": "MultiPolygon", "coordinates": [[area, hole], [second]]}),
    );
    assert_eq!(Vec::from_iter(parts), [1, 2, 3, 5, 10, 11, 12, 13]);
    // A feature over the hole fills it: overlapping features are joined.
    let feature = |rings: &[[[f64; 2]; 5]]| serde_json::json!({"type": "Feature", "properties": null, "geometry": polygon(rings)});
    let features = nodes(
        "features",
        serde_json::json!({
            "type": "FeatureCollection",
            "features": [feature(&[area, hole]), feature(&[square(21.03, 52.0, 21.2, 52.1)])],
        }),
    );
    assert_eq!(Vec::from_iter(features), [1, 2, 3, 5, 9, 10, 11]);
}

/// Two extracts sharing way 2, tagged differently: `(west, east)`.
fn write_two_dates(dir: &Path, west_date: Option<i64>, east_date: Option<i64>) -> [PathBuf; 2] {
    let nodes = [
        (1, 52.0, 21.0),
        (2, 52.0, 21.01),
        (3, 52.0, 21.02),
        (4, 52.0, 21.03),
    ];
    let write = |name: &str, own: FixtureWay<'_>, shared: FixtureTags<'_>, date| {
        let path = dir.join(name);
        let shared = FixtureWay {
            id: 2,
            nodes: &[2, 3],
            tags: shared,
        };
        let ways = if own.id < 2 {
            [own, shared]
        } else {
            [shared, own]
        };
        write_osm_pbf(&path, &nodes, &ways, &[]);
        set_header(&path, date, &[]);
        path
    };
    [
        write(
            "west.osm.pbf",
            FixtureWay {
                id: 1,
                nodes: &[1, 2],
                tags: RESIDENTIAL,
            },
            &[("highway", "residential"), ("name", "Western name")],
            west_date,
        ),
        write(
            "east.osm.pbf",
            FixtureWay {
                id: 3,
                nodes: &[3, 4],
                tags: RESIDENTIAL,
            },
            &[("highway", "residential"), ("name", "Eastern name")],
            east_date,
        ),
    ]
}

fn has_text(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

#[test]
fn a_road_in_two_extracts_comes_from_the_newest() {
    let date = 1_790_000_000;
    for (west, east, eastern, warned) in [
        (Some(date), Some(date + 10 * DAY), true, Some("10 days")),
        (Some(date + 25 * 3600), Some(date), false, Some("1 day ")),
        (Some(date), Some(date + 3600), true, None),
        // One date, or one missing: the first given.
        (Some(date), Some(date), false, None),
        (None, Some(date), false, Some("no date")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let [west, east] = write_two_dates(dir.path(), west, east);
        let (result, bytes) = compile_ok(&request(dir.path(), "both", &[&west, &east]));
        assert_eq!(result.node_count, 4);
        assert_eq!(has_text(&bytes, "Eastern name"), eastern, "{warned:?}");
        assert_eq!(has_text(&bytes, "Western name"), !eastern, "{warned:?}");
        match warned {
            Some(text) => {
                assert_eq!(result.input_warnings.len(), 1);
                assert!(
                    result.input_warnings[0].contains(text),
                    "{:?}",
                    result.input_warnings
                );
            }
            None => assert!(result.input_warnings.is_empty()),
        }
    }
}

#[test]
fn the_result_warns_of_one_country_for_all_and_of_extracts_without_roads() {
    let dir = tempfile::tempdir().unwrap();
    let [west, east] = write_two_dates(dir.path(), Some(5), Some(5));
    let clip = write_geojson(
        &dir.path().join("west.geojson"),
        &[&square(20.99, 51.9, 21.005, 52.1)],
    );
    let both = request(dir.path(), "both", &[&west, &east])
        .country("PL")
        .clip(clip);
    let (result, bytes) = compile_ok(&both);
    assert_eq!(Vec::from_iter(node_ids(&bytes)), [1, 2]);
    assert_eq!(result.input_warnings.len(), 2);
    assert!(result.input_warnings[0].contains("east.osm.pbf has no roads inside the clip polygon"));
    assert!(result.input_warnings[1].contains("read as PL's"));
    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["inputWarnings"].as_array().unwrap().len(), 2);
}

#[test]
fn extracts_that_cannot_be_cut_or_joined_fail_and_leave_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let [west, east] = write_two_dates(dir.path(), None, None);
    let away = write_geojson(
        &dir.path().join("away.geojson"),
        &[&square(1.0, 1.0, 2.0, 2.0)],
    );
    let unsorted = dir.path().join("unsorted.osm.pbf");
    write_osm_pbf(
        &unsorted,
        &[(3, 52.0, 21.02), (1, 52.0, 21.0), (2, 52.0, 21.01)],
        &[FixtureWay {
            id: 1,
            nodes: &[1, 2, 3],
            tags: RESIDENTIAL,
        }],
        &[],
    );
    let located = dir.path().join("located.osm.pbf");
    std::fs::copy(&east, &located).unwrap();
    set_header(&located, None, &["LocationsOnWays"]);
    let missing = dir.path().join("missing.osm.pbf");
    let before = tree(dir.path());
    for (request, reason) in [
        (
            request(dir.path(), "out", &[&west, &east]).clip(&away),
            "west.osm.pbf, east.osm.pbf have no roads inside the clip polygon",
        ),
        (
            request(dir.path(), "out", &[&west, &unsorted]),
            "unsorted.osm.pbf is not sorted",
        ),
        (
            request(dir.path(), "out", &[&west, &located]),
            "located.osm.pbf: it stores node locations",
        ),
        (
            request(dir.path(), "out", &[&west, &missing]),
            "missing.osm.pbf",
        ),
    ] {
        let error = compile_error(&request);
        assert_eq!(error.code(), "failed");
        assert!(error.to_string().contains(reason), "{error}");
        assert_eq!(tree(dir.path()), before, "{reason}");
    }
    // Alone, a file out of order can still be clipped.
    let around = write_geojson(
        &dir.path().join("around.geojson"),
        &[&square(20.0, 51.0, 22.0, 53.0)],
    );
    let (result, _) = compile_ok(&request(dir.path(), "alone", &[&unsorted]).clip(around));
    assert_eq!(result.node_count, 2);
}

#[test]
fn a_request_that_cannot_be_cut_or_joined_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let [west, east] = write_two_dates(dir.path(), None, None);
    let clip = write_geojson(
        &dir.path().join("clip.geojson"),
        &[&square(20.0, 51.0, 22.0, 53.0)],
    );
    let point = dir.path().join("point.geojson");
    std::fs::write(&point, r#"{"type": "Point", "coordinates": [21, 52]}"#).unwrap();
    let before = tree(dir.path());
    let plain = || request(dir.path(), "out", &[&west]);
    let container: ContainerSpec =
        serde_json::from_str(r#"{"map": "map.json", "container": 0, "haloM": 500}"#).unwrap();
    let mut over_an_input = plain().additional_inputs([&east]);
    over_an_input.output = east.clone();
    let mut over_the_clip = plain().clip(&clip);
    over_the_clip.output = clip.clone();
    for (request, reason) in [
        (plain().additional_inputs([""]), "input path is empty"),
        (plain().additional_inputs([&west]), "given twice"),
        (plain().additional_inputs([&east, &east]), "given twice"),
        (plain().clip(""), "path is empty"),
        (
            plain().clip(dir.path().join("none.geojson")),
            "none.geojson",
        ),
        (plain().clip(&west), "west.osm.pbf"),
        (plain().clip(&point), "polygon"),
        (over_an_input, "the output path is the input path"),
        (over_the_clip, "the output path is the clip polygon's"),
        (
            plain().clip(&clip).container(container.clone()),
            "without a clip polygon",
        ),
        (
            plain().additional_inputs([&east]).container(container),
            "from one extract",
        ),
    ] {
        let error = compile(&request, &CancelToken::new(), |_| {}).unwrap_err();
        assert_eq!(error.code(), "invalid_request", "{error}");
        assert!(error.to_string().contains(reason), "{reason}: {error}");
        assert_eq!(tree(dir.path()), before);
    }
}

#[test]
fn the_new_options_are_json_and_left_out_unless_given() {
    let json = r#"{"input": "poland.osm.pbf", "output": "tatras.mrt",
        "additionalInputs": ["slovakia.osm.pbf"], "clip": "tatras.geojson"}"#;
    let request: CompileRequest = serde_json::from_str(json).unwrap();
    assert_eq!(
        request,
        CompileRequest::new("poland.osm.pbf", "tatras.mrt")
            .additional_inputs(["slovakia.osm.pbf"])
            .clip("tatras.geojson")
    );
    let written = serde_json::to_value(&request).unwrap();
    assert_eq!(written["additionalInputs"][0], "slovakia.osm.pbf");
    let plain = serde_json::to_value(CompileRequest::new("a.osm.pbf", "a.mrt")).unwrap();
    assert!(plain.get("additionalInputs").is_none() && plain.get("clip").is_none());
}

/// A clip and two extracts, in a directory of their own.
fn prepared_request(dir: &Path) -> CompileRequest {
    let [west, east] = write_two_dates(dir, Some(1), Some(1));
    let clip = write_geojson(
        &dir.join("clip.geojson"),
        &[&square(20.0, 51.0, 22.0, 53.0)],
    );
    request(&dir.join("out"), "routing", &[&west, &east])
        .clip(clip)
        .scratch_dir(dir.join("scratch"))
}

#[test]
fn preparing_comes_first_and_the_overall_share_never_goes_back() {
    let dir = tempfile::tempdir().unwrap();
    let request = prepared_request(dir.path());
    let before = tree(dir.path());
    let (result, reports) = compile_collecting(&request, || false);
    result.unwrap();
    let mut seen = Vec::new();
    for report in &reports {
        if seen.last() != Some(&report.stage) {
            seen.push(report.stage);
        }
    }
    assert_eq!(seen, CompileStage::ALL);
    assert!(
        reports
            .windows(2)
            .all(|pair| pair[0].overall <= pair[1].overall)
    );
    assert_eq!(reports[0].overall, 0.0);
    let prepared = reports
        .iter()
        .rfind(|report| report.stage == CompileStage::PrepareInput)
        .unwrap();
    assert_eq!(prepared.stage_fraction, Some(1.0));
    assert!(prepared.overall > 0.0);
    assert_eq!(reports.last().unwrap().overall, 1.0);
    let mut after = before;
    after.extend(["out".to_string(), "out/routing.mrt".to_string()]);
    after.sort();
    assert_eq!(tree(dir.path()), after);
}

#[test]
fn a_job_that_prepares_its_input_starts_at_that_stage() {
    let dir = tempfile::tempdir().unwrap();
    let request = prepared_request(dir.path());
    assert_eq!(
        CompileProgress::before(&request).stage,
        CompileStage::PrepareInput
    );
    let whole = CompileRequest::new(&request.input, &request.output);
    assert_eq!(CompileProgress::before(&whole), CompileProgress::starting());
    let job = CompileJob::start(request, CancelToken::new());
    assert_eq!(job.wait().unwrap().node_count, 4);
}

#[test]
fn a_cancel_at_any_poll_of_a_prepared_compile_leaves_nothing_behind() {
    let count = |cancel_at: usize| {
        let dir = tempfile::tempdir().unwrap();
        let request = prepared_request(dir.path());
        let before = tree(dir.path());
        let polls = AtomicUsize::new(0);
        let (result, reports) = compile_collecting(&request, || {
            polls.fetch_add(1, Ordering::Relaxed) >= cancel_at
        });
        if let Err(error) = result {
            assert_eq!(error, CompileError::Cancelled, "poll {cancel_at}");
            assert_eq!(tree(dir.path()), before, "poll {cancel_at}");
        }
        let preparing = reports
            .iter()
            .all(|report| report.stage == CompileStage::PrepareInput);
        (polls.into_inner(), preparing)
    };
    let (total, _) = count(usize::MAX);
    let mut while_preparing = 0;
    for cancel_at in 0..total.min(60) {
        while_preparing += usize::from(count(cancel_at).1);
    }
    assert!(while_preparing > 5, "{while_preparing}");
}
