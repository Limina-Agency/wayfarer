//! `wayfarer scenario` and `wayfarer criticality` end to end, on the Monaco
//! fixture: request JSON in, result JSON or a GeoJSON layer out, with a
//! closure layer as the scenario.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde_json::Value;

/// A polygon across the roads between the port and the casino.
const FLOOD: &str = r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},
  "geometry":{"type":"Polygon","coordinates":[[[7.4205,43.7330],[7.4235,43.7330],[7.4235,43.7360],[7.4205,43.7360],[7.4205,43.7330]]]}}]}"#;

/// The casino and the port to Fontvieille and the east, each way.
const MATRIX: &str = r#"{"base": {"matrix": {
  "sources": [{"lat": 43.7384, "lng": 7.4246}, {"lat": 43.7311, "lng": 7.4197}],
  "targets": [{"lat": 43.7270, "lng": 7.4150}, {"lat": 43.7400, "lng": 7.4270}],
  "profile": "wheeled"}}}"#;

const CRITICALITY: &str = r#"{
  "origins": [{"lat": 43.7384, "lng": 7.4246}, {"lat": 43.7311, "lng": 7.4197}],
  "destinations": [{"lat": 43.7270, "lng": 7.4150}, {"lat": 43.7400, "lng": 7.4270}],
  "profile": "wheeled",
  "candidates": {"auto": {"bbox": {"minLat": 43.72, "minLng": 7.40, "maxLat": 43.76, "maxLng": 7.44},
                          "kinds": ["bridge", "tunnel"]}},
  "limit": 5}"#;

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
            .arg("compile")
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
        std::fs::write(path.join("flood.geojson"), FLOOD).unwrap();
        std::fs::write(path.join("matrix.json"), MATRIX).unwrap();
        std::fs::write(path.join("criticality.json"), CRITICALITY).unwrap();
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

/// Runs a command on the fixture package; its stdout, or a panic with stderr.
fn run(command: &str, args: &[&str]) -> Value {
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
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn a_closure_layer_is_the_scenario() {
    let without = run("scenario", &["--request", "matrix.json"]);
    assert_eq!(without["overlayCount"], 0);
    assert_eq!(without["matrix"]["summary"]["unchangedCount"], 4);

    let with = run(
        "scenario",
        &["--request", "matrix.json", "--closures", "flood.geojson"],
    );
    assert_eq!(with["kind"], "matrix");
    assert_eq!(with["overlayCount"], 1);
    assert!(with["overlayEdgeCount"].as_u64().unwrap() > 0);
    let cells = with["matrix"]["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 4);
    assert!(
        cells.iter().any(|cell| cell["status"] != "unchanged"),
        "the flood changes a trip: {cells:?}"
    );

    let layer = run(
        "scenario",
        &[
            "--request",
            "matrix.json",
            "--closures",
            "flood.geojson",
            "--geojson",
        ],
    );
    assert_eq!(layer["type"], "FeatureCollection");
    let features = layer["features"].as_array().unwrap();
    assert_eq!(features.len(), 4);
    for (feature, cell) in features.iter().zip(cells) {
        assert_eq!(feature["geometry"]["type"], "Point");
        assert_eq!(feature["properties"]["status"], cell["status"]);
        assert_eq!(feature["properties"]["deltaS"], cell["deltaS"]);
    }
}

#[test]
fn criticality_ranks_candidates_as_lines() {
    let result = run("criticality", &["--request", "criticality.json"]);
    assert_eq!(result["mode"], "matrix");
    assert_eq!(result["complete"], true);
    assert!(result["candidateCount"].as_u64().unwrap() > 0);
    let candidates = result["candidates"].as_array().unwrap();
    assert!(!candidates.is_empty() && candidates.len() <= 5);
    assert_eq!(candidates[0]["rank"], 1);

    let layer = run(
        "criticality",
        &["--request", "criticality.json", "--geojson"],
    );
    let features = layer["features"].as_array().unwrap();
    assert_eq!(features.len(), candidates.len());
    for (feature, candidate) in features.iter().zip(candidates) {
        assert!(
            ["LineString", "MultiLineString"]
                .contains(&feature["geometry"]["type"].as_str().unwrap()),
            "{feature}"
        );
        assert_eq!(feature["properties"]["rank"], candidate["rank"]);
        assert_eq!(
            feature["properties"]["totalExtraS"],
            candidate["totalExtraS"]
        );
    }
}
