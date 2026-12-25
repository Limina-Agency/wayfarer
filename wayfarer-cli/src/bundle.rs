//! `wayfarer split`: an extract cut into the inputs of a container map's
//! containers. `wayfarer compile-bundle`: every container of a map compiled
//! from one extract, side by side within a memory budget, the bundle's
//! manifest, and beside it what its first routes would measure otherwise.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use clap::Args;
use wayfarer::MobilityProfile;
use wayfarer::regions::{Bundle, BundleValidation};
use wayfarer_compiler::bundle_compile::{BundleCompile, compile_bundle};
use wayfarer_package::CancelToken;
use wayfarer_package::container_map::ContainerMap;

use crate::{Failure, print_json};

/// Split an extract into one input per container of a container map
/// (`c{index}.osm.pbf` in the output directory): the road ways with a node
/// within the halo of the container's cells, whole, with their nodes
/// and relations. Prints what each holds as JSON.
#[derive(Debug, Args)]
pub(crate) struct SplitArgs {
    /// The OpenStreetMap extract.
    #[arg(value_name = "input.osm.pbf")]
    input: PathBuf,
    /// The container map (`wayfarer partition`).
    #[arg(long, value_name = "map.json")]
    map: PathBuf,
    /// The output directory.
    #[arg(short, long, value_name = "DIR")]
    output: PathBuf,
    /// How far past a container's cells its input reaches, in metres.
    #[arg(long, value_name = "M", default_value_t = 2000)]
    halo_m: u32,
    /// Worker threads (default: every core).
    #[arg(long, value_name = "N")]
    threads: Option<NonZeroUsize>,
    /// Road nodes located per pass over the ways (default: as many as six
    /// tenths of the memory available holds). When they all fit in one
    /// pass, one read of the extract's nodes holds them in memory, about 20
    /// bytes each; otherwise the nodes are read once into a file of the road
    /// nodes' locations and each pass takes about 10 bytes a node.
    #[arg(long, value_name = "N", conflicts_with = "roads")]
    nodes_per_pass: Option<usize>,
    /// The road extract `wayfarer partition --keep-roads DIR` kept from the
    /// same extract: its ways, relations, node locations and tagged nodes
    /// are read from DIR instead of found again, so the extract itself is
    /// not read (only its length is checked), which skips most of the
    /// split's time. The inputs are the same. DIR is left as it is.
    #[arg(long, value_name = "DIR")]
    roads: Option<PathBuf>,
}

/// Compile every container of a container map from one extract: split it
/// (as `wayfarer split`), compile the containers biggest first, as many at
/// once as their predicted peak memory fits the budget, and write
/// `manifest.json` next to the packages (`c{index}.mrt`), with the car's and
/// the walker's landmarks (`manifest.landmarks-*.bin`) and the portals
/// (`manifest.portals.bin`), which the bundle's first routes would measure
/// otherwise. Prints the report as JSON.
#[derive(Debug, Args)]
pub(crate) struct CompileBundleArgs {
    /// The OpenStreetMap extract, holding every container of the map.
    #[arg(value_name = "input.osm.pbf", required_unless_present = "inputs")]
    input: Option<PathBuf>,
    /// The container map (`wayfarer partition`).
    #[arg(long, value_name = "map.json")]
    map: PathBuf,
    /// The output directory.
    #[arg(short, long, value_name = "DIR")]
    output: PathBuf,
    /// How far past a container's cells its input reaches, in metres.
    #[arg(long, value_name = "M", default_value_t = 2000)]
    halo_m: u32,
    /// Threads in all (default: every core).
    #[arg(long, value_name = "N")]
    threads: Option<NonZeroUsize>,
    /// The memory the compiles running at once may use, in GiB, by their
    /// predicted peaks (default: three quarters of the machine's).
    #[arg(long, value_name = "GIB")]
    memory_gib: Option<f64>,
    /// The ISO 3166-1 country code every container is compiled for.
    #[arg(long, value_name = "CC")]
    country: Option<String>,
    /// Keep the split inputs in `inputs/` (otherwise each goes once its
    /// container compiled).
    #[arg(long)]
    keep_inputs: bool,
    /// Compile the inputs `wayfarer split` already wrote in DIR for the
    /// same map and halo instead of splitting an extract (they are kept).
    #[arg(long, value_name = "DIR", conflicts_with = "input")]
    inputs: Option<PathBuf>,
    /// Split with the road extract `wayfarer partition --keep-roads DIR`
    /// kept from the same extract (as `wayfarer split --roads`). DIR is
    /// left as it is.
    #[arg(long, value_name = "DIR", conflicts_with = "inputs")]
    roads: Option<PathBuf>,
}

fn threads(requested: Option<NonZeroUsize>) -> usize {
    requested.map_or_else(
        || std::thread::available_parallelism().map_or(1, NonZeroUsize::get),
        NonZeroUsize::get,
    )
}

/// The memory this process may use, in bytes: the machine's, or a control
/// group's limit when lower (8 GiB when it can't be read).
fn machine_memory() -> u64 {
    wayfarer_compiler::memory::memory_total_or_default()
}

fn read_map(path: &PathBuf) -> Result<ContainerMap, Failure> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    ContainerMap::from_json(&text)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))
}

pub(crate) fn split(args: SplitArgs) -> Result<(), Failure> {
    let map = read_map(&args.map)?;
    let started = std::time::Instant::now();
    let on_event = |line: &str| eprintln!("{:8.1} s  {line}", started.elapsed().as_secs_f64());
    let report = match &args.roads {
        Some(roads) => wayfarer_compiler::split::split_by_map_from_roads(
            &args.input,
            &map,
            args.halo_m,
            &args.output,
            threads(args.threads),
            roads,
            &on_event,
        ),
        None => wayfarer_compiler::split::split_by_map_with(
            &args.input,
            &map,
            args.halo_m,
            &args.output,
            threads(args.threads),
            args.nodes_per_pass,
            &on_event,
        ),
    }
    .map_err(|error| Failure::new(format!("{}: {error}", args.input.display())))?;
    print_json(&report)
}

pub(crate) fn compile_bundle_command(args: CompileBundleArgs) -> Result<(), Failure> {
    let memory_budget = args.memory_gib.map_or(machine_memory() / 4 * 3, |gib| {
        (gib * f64::from(1u32 << 30)) as u64
    });
    let job = BundleCompile {
        input: args.input.unwrap_or_default(),
        map: args.map,
        out_dir: args.output,
        halo_m: args.halo_m,
        threads: threads(args.threads),
        memory_budget,
        country: args.country,
        keep_inputs: args.keep_inputs,
        split_inputs: args.inputs,
        roads: args.roads,
    };
    let started = std::time::Instant::now();
    let on_event = |event: &str| eprintln!("{:8.1} s  {event}", started.elapsed().as_secs_f64());
    let report = compile_bundle(&job, &CancelToken::new(), &on_event)
        .map_err(|error| Failure::new(error.to_string()))?;
    on_event("storing the landmarks and portals");
    // The bundle is whole without them: its first routes find them again.
    if let Err(error) = store_overlay(&report.manifest) {
        eprintln!("warning: the landmarks and portals were not stored: {error}");
    }
    print_json(&report)
}

/// Stores the landmarks of the car and walking overlays and the portals of
/// the bundle just compiled at `manifest`, beside it.
fn store_overlay(manifest: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let bundle = Bundle::open_with(
        manifest,
        &BundleValidation::Trusted(compiled_tokens(manifest)?),
    )?;
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        bundle.store_landmarks(profile)?;
    }
    bundle.store_portals()?;
    Ok(())
}

/// Trust tokens for the packages of the bundle just compiled at `manifest`:
/// each compile checked the package it wrote, and reading a continent's
/// again takes most of a minute.
fn compiled_tokens(manifest: &Path) -> Result<BTreeMap<String, String>, std::io::Error> {
    let parsed: wayfarer_package::bundle::Manifest =
        serde_json::from_str(&std::fs::read_to_string(manifest)?)?;
    let base = manifest.parent().unwrap_or(Path::new("."));
    let mut tokens = BTreeMap::new();
    for region in parsed.regions {
        let stamp = std::fs::metadata(base.join(&region.path))?;
        if let Some(token) = wayfarer_package::format::trust_token(&region.content_hash, &stamp) {
            tokens.insert(region.path, token);
        }
    }
    Ok(tokens)
}
