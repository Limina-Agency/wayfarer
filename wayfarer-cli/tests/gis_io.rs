//! The query commands' GIS layers end to end, on the Monaco fixture.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;

use serde_json::Value;

const SITES: &str = "id,name,lat,lon\n\
                     h1,Casino,43.7384,7.4246\n\
                     h2,Port,43.7311,7.4197\n\
                     h3,East,43.7400,7.4270\n\
                     h4,Fontvieille,43.7270,7.4150\n";

/// A polygon across the roads between the port and the casino.
const FLOOD: &str = r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},
  "geometry":{"type":"Polygon","coordinates":[[[7.4205,43.7330],[7.4235,43.7330],[7.4235,43.7360],[7.4205,43.7360],[7.4205,43.7330]]]}}]}"#;

struct Fixture {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    package: PathBuf,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let package = path.join("monaco.mrt");
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let output = wayfarer()
            .args(["compile"])
            .arg(&pbf)
            .arg("-o")
            .arg(&package)
            .args(["--threads", "2"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::write(path.join("sites.csv"), SITES).unwrap();
        std::fs::write(path.join("flood.geojson"), FLOOD).unwrap();
        Fixture {
            _dir: dir,
            dir: path,
            package,
        }
    })
}

fn wayfarer() -> Command {
    Command::new(env!("CARGO_BIN_EXE_wayfarer"))
}

/// Runs a query on the fixture package; its stdout, or a panic with stderr.
fn query(command: &str, args: &[&str]) -> String {
    let fixture = fixture();
    let output = wayfarer()
        .current_dir(&fixture.dir)
        .arg(command)
        .arg(&fixture.package)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{command} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn features(text: &str) -> Vec<Value> {
    let value: Value = serde_json::from_str(text).unwrap();
    assert_eq!(value["type"], "FeatureCollection");
    value["features"].as_array().unwrap().clone()
}

fn matrix_from_stdin(request: &Value) -> Output {
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/routing/short_road.mrt");
    let mut child = wayfarer()
        .arg("matrix")
        .arg(package)
        .args(["--request", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn matrix_reports_the_request_size_error_on_stderr() {
    let request = serde_json::json!({
        "profile": "wheeled",
        "sources": vec![serde_json::json!({"lat": 52, "lng": 21.0002}); 1001],
        "targets": vec![serde_json::json!({"lat": 52, "lng": 21.0018}); 1001],
    });
    let output = matrix_from_stdin(&request);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(
        message.contains("matrix cells") && message.contains("1000000"),
        "{message}"
    );
}

#[test]
fn matrix_preserves_reachable_and_unreachable_cells() {
    let mut request = serde_json::json!({
        "profile": "wheeled",
        "sources": [{"lat": 52, "lng": 21.0002}],
        "targets": [{"lat": 52, "lng": 21.0018}],
    });
    for status in ["reachable", "unreachable"] {
        let output = matrix_from_stdin(&request);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        let cells = result["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0]["status"], status);
        if status == "reachable" {
            assert!((cells[0]["distanceM"].as_f64().unwrap() - 109.53).abs() < 0.1);
        } else {
            assert_eq!(cells[0]["failureReason"], "beyond_limit");
        }
        request["maxDistanceM"] = 1.into();
    }
}

#[test]
fn a_matrix_from_a_csv_layer_is_a_long_table() {
    let text = query("matrix", &["--sources", "sites.csv", "--format", "csv"]);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "sourceId,targetId,status,distanceM,durationS,cost"
    );
    assert_eq!(lines.len(), 1 + 16);
    assert!(lines[2].starts_with("h1,h2,reachable,"), "{}", lines[2]);
    assert!(lines[1].starts_with("h1,h1,reachable,0.0,"), "{}", lines[1]);
}

#[test]
fn closures_lengthen_the_paths_through_them() {
    let open = query("matrix", &["--sources", "sites.csv", "--format", "csv"]);
    let closed = query(
        "matrix",
        &[
            "--sources",
            "sites.csv",
            "--closures",
            "flood.geojson",
            "--format",
            "csv",
        ],
    );
    let duration = |text: &str, pair: &str| -> f64 {
        let line = text.lines().find(|line| line.starts_with(pair)).unwrap();
        line.split(',').nth(4).unwrap().parse().unwrap()
    };
    assert!(duration(&closed, "h2,h1,") > duration(&open, "h2,h1,") + 10.0);
    assert_eq!(duration(&closed, "h1,h3,"), duration(&open, "h1,h3,"));
}

#[test]
fn matrix_geojson_draws_paths_or_straight_lines() {
    let straight = features(&query("matrix", &["--sources", "sites.csv", "--geojson"]));
    assert_eq!(straight.len(), 16);
    assert!(
        straight[0]["geometry"].is_null(),
        "a point to itself has no line"
    );
    assert_eq!(
        straight[1]["geometry"]["coordinates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(straight[1]["properties"]["sourceId"], "h1");
    assert_eq!(straight[1]["properties"]["targetId"], "h2");
    let paths = features(&query(
        "matrix",
        &["--sources", "sites.csv", "--geojson", "--lines", "paths"],
    ));
    assert!(
        paths[1]["geometry"]["coordinates"]
            .as_array()
            .unwrap()
            .len()
            > 2
    );
}

#[test]
fn nearest_answers_for_every_source_of_a_layer() {
    let hits = features(&query(
        "nearest",
        &[
            "--sources",
            "sites.csv",
            "--targets",
            "sites.csv",
            "-k",
            "2",
            "--geojson",
        ],
    ));
    assert_eq!(hits.len(), 8);
    assert_eq!(hits[0]["properties"]["rank"], 1);
    assert_eq!(hits[0]["properties"]["targetId"], "h1");
    assert_eq!(hits[1]["properties"]["rank"], 2);
    let json: Value = serde_json::from_str(&query(
        "nearest",
        &["--sources", "sites.csv", "--target", "43.74,7.427"],
    ))
    .unwrap();
    assert_eq!(json.as_array().unwrap().len(), 4);
    assert_eq!(json[3]["id"], "h4");
    assert_eq!(json[3]["result"]["hits"][0]["targetIndex"], 0);
}

#[test]
fn a_trip_csv_is_the_visiting_order() {
    let text = query(
        "trip",
        &[
            "--stops",
            "sites.csv",
            "--end",
            "return_to_start",
            "-o",
            "-",
            "--format",
            "csv",
        ],
    );
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 5);
    assert!(lines[0].starts_with("lat,lng,stopId,sequence,distanceM,durationS"));
    assert!(lines[1].contains(",h1,1,0.0,0.0,"));
    let layer = features(&query("trip", &["--stops", "sites.csv", "--geojson"]));
    let legs = layer
        .iter()
        .filter(|feature| feature["geometry"]["type"] == "LineString")
        .count();
    assert_eq!(layer.len() - legs, 4);
    assert_eq!(legs, 3);
}

#[test]
fn isochrones_per_origin_and_per_area() {
    let each = features(&query(
        "isochrone",
        &[
            "--origins",
            "sites.csv",
            "--each",
            "--minutes",
            "2",
            "--minutes",
            "4",
            "--geojson",
        ],
    ));
    assert_eq!(each.len(), 8);
    assert_eq!(each[0]["geometry"]["type"], "MultiPolygon");
    assert_eq!(each[0]["properties"]["originId"], "h1");
    assert_eq!(each[1]["properties"]["minutes"], 4.0);
    let together = features(&query(
        "isochrone",
        &["--origins", "sites.csv", "--minutes", "3", "--geojson"],
    ));
    assert_eq!(together.len(), 1);
    assert_eq!(together[0]["properties"]["contour"], 180.0);
    let areas = features(&query(
        "isochrone",
        &[
            "--areas",
            "flood.geojson",
            "--distance-m",
            "500",
            "--geojson",
        ],
    ));
    assert_eq!(areas.len(), 1);
    assert_eq!(areas[0]["properties"]["areaId"], 0);
    assert_eq!(areas[0]["properties"]["metric"], "distance_m");
}

#[test]
fn a_gpx_track_matches_onto_the_roads() {
    let route = features(&query(
        "route",
        &[
            "--from",
            "43.7384,7.4246",
            "--to",
            "43.7270,7.4150",
            "--geojson",
        ],
    ));
    let line = route[0]["geometry"]["coordinates"].as_array().unwrap();
    let mut gpx =
        String::from(r#"<?xml version="1.0"?><gpx version="1.1"><trk><name>van 1</name><trkseg>"#);
    for (index, point) in line.iter().step_by(3).enumerate() {
        gpx.push_str(&format!(
            r#"<trkpt lat="{}" lon="{}"><time>2024-05-01T10:{:02}:{:02}Z</time></trkpt>"#,
            point[1].as_f64().unwrap() + 0.00003,
            point[0],
            index / 60,
            index % 60
        ));
    }
    gpx.push_str("</trkseg></trk></gpx>");
    std::fs::write(fixture().dir.join("track.gpx"), gpx).unwrap();
    let matched = features(&query(
        "match",
        &["--track", "track.gpx", "--samples", "--geojson"],
    ));
    let paths: Vec<&Value> = matched
        .iter()
        .filter(|feature| feature["properties"]["kind"] == "path")
        .collect();
    assert!(!paths.is_empty());
    assert_eq!(paths[0]["properties"]["trackId"], "van 1");
    assert!(
        matched
            .iter()
            .any(|feature| feature["properties"]["kind"] == "sample")
    );
    let json: Value = serde_json::from_str(&query("match", &["--track", "track.gpx"])).unwrap();
    assert!(json["matchedSampleCount"].as_u64().unwrap() > 10);
}

#[test]
fn snapped_points_keep_their_ids_and_properties() {
    let text = query("snap", &["--points", "sites.csv", "--format", "csv"]);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "lat,lng,id,snapped,snapDistanceM,edgeId,name");
    assert_eq!(lines.len(), 5);
    assert!(lines[1].contains(",h1,true,") && lines[1].ends_with(",Casino"));
}

#[test]
fn route_through_a_stops_layer_names_its_locations() {
    let layer = features(&query("route", &["--stops", "sites.csv", "--geojson"]));
    assert_eq!(layer[0]["geometry"]["type"], "LineString");
    assert_eq!(layer[0]["properties"]["legs"], 3);
    assert_eq!(layer[4]["properties"]["stopId"], "h4");
}

#[test]
fn output_files_take_their_format_from_the_extension() {
    query("matrix", &["--sources", "sites.csv", "-o", "out.csv"]);
    query("matrix", &["--sources", "sites.csv", "-o", "out.geojson"]);
    let dir = &fixture().dir;
    let csv = std::fs::read_to_string(dir.join("out.csv")).unwrap();
    assert!(csv.starts_with("sourceId,targetId,"));
    let geojson = std::fs::read_to_string(dir.join("out.geojson")).unwrap();
    assert_eq!(features(&geojson).len(), 16);
}

#[test]
fn a_projected_layer_is_refused_with_a_hint() {
    let fixture = fixture();
    std::fs::write(
        fixture.dir.join("projected.csv"),
        "id,x,y\n1,566000.0,244000.0\n",
    )
    .unwrap();
    let output = wayfarer()
        .current_dir(&fixture.dir)
        .args(["snap"])
        .arg(&fixture.package)
        .args(["--points", "projected.csv"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("EPSG:4326"), "{stderr}");
}
