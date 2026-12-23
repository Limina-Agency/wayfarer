//! Stores the CCH search arcs in a compiled package or container, as a
//! compile with `--stored-potentials` does, and a container's portal bounds
//! with them. For packages compiled before the engine stored them, or under
//! another revision of the turn costs they count. `OUT` may be `IN`.
//!
//! The arcs weigh the stored costs, which have no slopes. In a package with
//! elevation name `wheeled` alone: the engine then builds the walking bounds
//! with slopes on the first walk, and would keep to stored flat ones.
//!
//! ```sh
//! cargo run --release -p wayfarer --example store_search_arcs -- \
//!     in.mrt out.mrt all|wheeled[,on_foot,...]
//! ```

use std::path::Path;
use std::time::Instant;

use wayfarer::MobilityProfile;
use wayfarer_package::format::PackageFile;
use wayfarer_package::region::with_search_arcs;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(input), Some(output), Some(which)) = (args.next(), args.next(), args.next()) else {
        return Err("usage: store_search_arcs IN OUT all|PROFILE,...".into());
    };
    let started = Instant::now();
    let columns = {
        let file = PackageFile::open(Path::new(&input))?;
        if which == "all" {
            (1 << file.counts().column_count) - 1
        } else {
            let mut columns = 0;
            for name in which.split(',') {
                let profile: MobilityProfile = serde_json::from_value(name.into())?;
                let column = file.view().profiles.column(profile);
                columns |= 1 << column.ok_or_else(|| format!("no cost column for {name}"))?;
            }
            columns
        }
    };
    let package = std::fs::read(&input)?;
    let stored = with_search_arcs(&package, columns)?;
    PackageFile::write_file(Path::new(&output), &stored)?;
    println!(
        "{} -> {} bytes in {:.1} s",
        package.len(),
        stored.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
