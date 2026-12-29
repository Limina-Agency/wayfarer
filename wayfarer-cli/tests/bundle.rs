//! `wayfarer partition` and `compile-bundle` on the Monaco fixture, through
//! the binary.

use std::path::Path;
use std::process::Command;

use wayfarer::MobilityProfile;
use wayfarer::regions::Bundle;

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("warning"), "{stderr}");
    String::from_utf8(output.stdout).unwrap()
}

/// `compile-bundle` leaves the landmarks and portals beside the manifest,
/// the ones the bundle would store itself, so its first routes read them.
#[test]
fn compile_bundle_stores_the_landmarks_and_portals() {
    let wayfarer = || Command::new(env!("CARGO_BIN_EXE_wayfarer"));
    let dir = tempfile::tempdir().unwrap();
    let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    let (map, out) = (dir.path().join("map.json"), dir.path().join("bundle"));
    run(wayfarer()
        .arg("partition")
        .arg(&pbf)
        .arg("-o")
        .arg(&map)
        .args(["--container-edges", "2000"]));
    let report: serde_json::Value = serde_json::from_str(&run(wayfarer()
        .arg("compile-bundle")
        .arg(&pbf)
        .arg("--map")
        .arg(&map)
        .arg("-o")
        .arg(&out)
        .args(["--country", "MC", "--halo-m", "500", "--threads", "2"])))
    .unwrap();
    assert!(report["containers"].as_array().unwrap().len() > 1);

    let manifest = out.join("manifest.json");
    assert_eq!(report["manifest"], manifest.to_str().unwrap());
    let stored = || {
        let mut files = std::fs::read_dir(&out)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "bin"))
            .map(|path| (path.clone(), std::fs::read(path).unwrap()))
            .collect::<Vec<_>>();
        files.sort();
        files
    };
    let written = stored();
    assert_eq!(
        written.len(),
        3,
        "a car's and a walker's landmarks, portals"
    );
    // Stored anew, by a bundle that finds none, they are the same files.
    for (path, _) in &written {
        std::fs::remove_file(path).unwrap();
    }
    let bundle = Bundle::open(&manifest).unwrap();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        bundle.store_landmarks(profile).unwrap();
    }
    bundle.store_portals().unwrap();
    assert!(stored() == written);
}
