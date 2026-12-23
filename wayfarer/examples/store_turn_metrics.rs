//! Stores turn metrics in a compiled package, as a compile with
//! `--stored-turn-metrics` does: copies the package, builds the metrics from
//! the copy and appends them.
//!
//! ```sh
//! cargo run --release -p wayfarer --example store_turn_metrics -- \
//!     in.mrt out.mrt wheeled[,on_foot,...]
//! ```

use std::path::PathBuf;
use std::time::Instant;

use wayfarer_costing::turns::{StoredTurnMetric, build_turn_metrics};
use wayfarer_package::format::PackageFile;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(output), Some(which)) = (args.next(), args.next(), args.next()) else {
        return Err("usage: store_turn_metrics IN OUT PROFILE,...".into());
    };
    let output = PathBuf::from(output);
    let metrics = which
        .split(',')
        .map(|name| serde_json::from_value(name.into()).map(StoredTurnMetric::of))
        .collect::<Result<Vec<_>, _>>()?;
    std::fs::copy(&input, &output)?;
    let started = Instant::now();
    let turns = {
        let file = PackageFile::open(&output)?;
        build_turn_metrics(&file.view(), &metrics, &|| Ok(()))?
    };
    let built = started.elapsed().as_secs_f64();
    let added = PackageFile::append_turn_metrics(&output, &turns)?;
    println!(
        "built in {built:.1} s, added {:.1} MiB in {:.1} s",
        added as f64 / f64::from(1 << 20),
        started.elapsed().as_secs_f64() - built,
    );
    Ok(())
}
