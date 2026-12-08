//! `wayfarer export` on the Monaco fixture, through the binary.

use std::path::Path;
use std::process::Command;

use wayfarer_compiler::{CancelToken, CompileRequest, compile};

fn wayfarer() -> Command {
    Command::new(env!("CARGO_BIN_EXE_wayfarer"))
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn exports_layers_in_each_format() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    let package = dir.path().join("monaco.mrt");
    compile(
        &CompileRequest::new(&pbf, &package).country("MC"),
        &CancelToken::new(),
        |_| {},
    )
    .unwrap();
    let info: serde_json::Value =
        serde_json::from_str(&run(wayfarer().arg("info").arg(&package))).unwrap();
    let edge_count = info["edgeCount"].as_u64().unwrap();

    // The format from the extension, the summary on stdout.
    let seq = dir.path().join("edges.geojsons");
    let summary: serde_json::Value = serde_json::from_str(&run(wayfarer()
        .arg("export")
        .arg(&package)
        .arg("-o")
        .arg(&seq)
        .args(["--profile", "wheeled,on_foot"])))
    .unwrap();
    assert_eq!(summary["format"], "geojsonseq");
    assert_eq!(summary["layers"][0]["featureCount"], edge_count);
    let text = std::fs::read_to_string(&seq).unwrap();
    assert_eq!(text.matches('\u{1e}').count() as u64, edge_count);
    for record in text.split('\u{1e}').skip(1) {
        let feature: serde_json::Value = serde_json::from_str(record).unwrap();
        assert!(feature["properties"]["onFootAccess"].is_boolean());
        assert!(feature["properties"].get("trackedAccess").is_none());
    }

    // Every layer to files of their own, CSV.
    let csv = dir.path().join("network.csv");
    let summary: serde_json::Value = serde_json::from_str(&run(wayfarer()
        .arg("export")
        .arg(&package)
        .args(["--layer", "all", "-o"])
        .arg(&csv)))
    .unwrap();
    for layer in ["edges", "components", "unreachable", "restrictions"] {
        let file = dir.path().join(format!("network-{layer}.csv"));
        let header = std::fs::read_to_string(&file).unwrap();
        assert!(header.starts_with("WKT,"), "{layer}");
    }
    assert_eq!(summary["layers"].as_array().unwrap().len(), 4);
    assert_eq!(summary["connectivity"].as_array().unwrap().len(), 5);

    // A box to stdout, newline-delimited.
    let lines = run(wayfarer().arg("export").arg(&package).args([
        "--bbox",
        "7.418,43.730,7.425,43.736",
        "--format",
        "geojsonl",
    ]));
    let count = lines.lines().count() as u64;
    assert!(count > 0 && count < edge_count);

    // An extension that names no format needs --format.
    let output = wayfarer()
        .arg("export")
        .arg(&package)
        .arg("-o")
        .arg(dir.path().join("edges.gpkg"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--format"));
}
