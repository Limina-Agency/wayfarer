//! `wayfarer compile`: a routing package from an OpenStreetMap extract, with
//! human progress on stderr and the result as JSON on stdout, or the host
//! protocol's JSON events (`--protocol`, see `protocol.rs`).

use std::io::Read;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use clap::Args;
use wayfarer_compiler::{
    AttributeGroups, CancelToken, CompileError, CompileProgress, CompileRequest, CompileStage,
    MemoryProfile, MobilityProfile, StoredPotential, StoredPotentialSet, StoredPotentials,
    StoredTurnMetrics, compile,
};

use crate::query::parse_profile;
use crate::{Failure, protocol};
use wayfarer::wire::Warning;
use wayfarer_package::format::PackageFormat;

/// The exit status of a cancelled compile (as for SIGINT).
pub(crate) const CANCELLED_STATUS: i32 = 130;

/// Compile an OpenStreetMap extract (.osm.pbf) into a routing package.
///
/// Progress goes to stderr and the result (path, size, dataset hash, format
/// and costing versions, counts, build report) to stdout as JSON. Ctrl-C
/// cancels: the compile removes its scratch and partial files and exits with
/// status 130.
///
/// Instead of paths and flags, `--request` takes the compile as JSON
/// ({"input", "additionalInputs", "clip", "output", "scratchDir", "graphId", "country", "timeZone", "memory":
/// "standard"|"low", "threads", "profiles", "storedPotentials", "storedTurnMetrics", "container"}), the same
/// JSON the C ABI takes.
/// With `--protocol` the command speaks the host protocol (version 1): JSON
/// events on stdout, for applications that run the compiler as a child
/// process; see the wayfarer-cli README.
#[derive(Debug, Args)]
pub(crate) struct CompileArgs {
    /// The OpenStreetMap extract, or several to compile into one package
    /// (for an area across their borders). Where they overlap the newest is
    /// used; the package has one country and time zone.
    #[arg(
        value_name = "input.osm.pbf",
        required_unless_present = "request",
        conflicts_with = "request"
    )]
    inputs: Vec<PathBuf>,
    /// Where to write the package (replaced only by a complete one).
    #[arg(
        short,
        long,
        value_name = "routing.mrt",
        required_unless_present = "request",
        conflicts_with = "request"
    )]
    output: Option<PathBuf>,
    /// Compile only the roads inside the polygons of a GeoJSON file. A road
    /// with a node inside is kept whole; one that crosses the area without a
    /// node inside is left out.
    #[arg(long, value_name = "area.geojson", conflicts_with = "request")]
    clip: Option<PathBuf>,
    /// The ISO country code recorded in the package.
    #[arg(long, value_name = "CC", conflicts_with = "request")]
    country: Option<String>,
    /// The package's time zone, the local time of its conditional
    /// restrictions: an IANA zone (Europe/Warsaw) or a POSIX TZ rule
    /// [default: the country's zone when it has one rule, else UTC].
    #[arg(long, value_name = "ZONE", conflicts_with = "request")]
    time_zone: Option<String>,
    /// The package's graph id [default: the input's name without .osm.pbf].
    #[arg(long, value_name = "ID", conflicts_with = "request")]
    graph_id: Option<String>,
    /// Where to keep scratch files; the compile works in a fresh directory
    /// inside it and removes that [default: the output's directory].
    #[arg(long, value_name = "DIR", conflicts_with = "request")]
    scratch_dir: Option<PathBuf>,
    /// Use less memory, more slowly (smaller ingest batches and queues). The
    /// package's bytes are the same.
    #[arg(long, conflicts_with = "request")]
    low_memory: bool,
    /// Threads for the compile [default: all cores].
    /// The package's bytes are the same for any count.
    #[arg(long, value_name = "N", conflicts_with = "request")]
    threads: Option<NonZeroUsize>,
    /// The profiles whose costs the package stores, comma-separated
    /// (wheeled, on_foot, tracked, emergency, legged, bicycle, truck); the
    /// engine derives the others' on first use. Bicycle and truck need their
    /// attribute group (`--attributes`). Each stored profile adds about 8 bytes an edge
    /// [default: wheeled,on_foot].
    #[arg(
        long,
        value_name = "P,...",
        value_delimiter = ',',
        value_parser = parse_profile,
        conflicts_with = "request"
    )]
    profiles: Option<Vec<MobilityProfile>>,
    /// The CCH potentials the package stores, which the engine then reads
    /// in place instead of building on a profile's first route: none, or
    /// any of all (every stored profile's search arcs), profiles (wheeled,
    /// on_foot, …: the search arcs of the column the profile routes on) and
    /// topology (what a profile with costs of its own customizes on),
    /// comma-separated [default: wheeled,on_foot].
    #[arg(
        long,
        value_name = "WHICH,...",
        value_parser = parse_stored_potentials,
        conflicts_with = "request"
    )]
    stored_potentials: Option<StoredPotentials>,
    /// The turn metrics the package stores, read in place: none, or
    /// profiles with a stored column (wheeled, on_foot, …), comma-separated.
    /// A vehicle's answers its large matrices, a walker's speeds up its long
    /// routes. A metric about doubles a package [default: none].
    #[arg(
        long,
        value_name = "P,...",
        value_parser = parse_stored_turn_metrics,
        conflicts_with = "request"
    )]
    stored_turn_metrics: Option<StoredTurnMetrics>,
    /// The optional attribute groups the package stores: all, none, or any
    /// of bicycle, truck, road-flags and lane-connectivity, comma-separated.
    /// The bicycle and truck groups also give the package those routing
    /// profiles. All four
    /// add about 0.4 % to a package. `elevation` (not part of all) stores
    /// climb, descent and grades per road segment from `--terrain`, about
    /// 3.3 % [default: none].
    #[arg(
        long,
        value_name = "GROUP,...",
        value_parser = parse_attribute_groups,
        conflicts_with = "request"
    )]
    attributes: Option<AttributeGroups>,
    /// The terrain file (`wayfarer terrain compile`) the elevation group
    /// samples heights from.
    #[arg(long, value_name = "FILE", conflicts_with = "request")]
    terrain: Option<PathBuf>,
    /// The package format to write: 3 (the default), or 2 for engines
    /// older than 0.6.
    #[arg(
        long,
        value_name = "N",
        hide = true,
        value_parser = parse_package_format,
        conflicts_with = "request"
    )]
    package_format: Option<PackageFormat>,
    /// Keep an array per edge field instead of packing them, for engines of
    /// 0.8: the package is about a quarter larger.
    #[arg(long, hide = true, conflicts_with = "request")]
    unpacked_edges: bool,
    /// Compile one container of a bundle, as the JSON in FILE says (the
    /// request's "container"): {"map": "map.json", "container": N, "haloM"}
    /// for a container of a map from `wayfarer partition`, or
    /// {"boundary": "west.geojson", "regionId", "neighbourId", "bundleId",
    /// "bandM", "haloM", "frozenCut"} for a band cut along a border. The
    /// input must hold the container whole with a halo; nodes beyond it
    /// become stubs of their containers.
    #[arg(long, value_name = "FILE", conflicts_with = "request")]
    container: Option<PathBuf>,
    /// Take the compile as JSON from FILE, or from stdin with `-`.
    #[arg(long, value_name = "FILE")]
    request: Option<PathBuf>,
    /// Speak the host protocol: JSON events on stdout (needs --request).
    #[arg(long, requires = "request", conflicts_with_all = ["inputs", "output"])]
    protocol: bool,
    /// Host protocol: the parent holds stdin open; EOF cancels the compile.
    #[arg(long, requires = "protocol")]
    parent_stdin: bool,
}

impl CompileArgs {
    /// The request the paths and flags describe (`None` with `--request`).
    pub(crate) fn request_from_flags(&self) -> Option<Result<CompileRequest, String>> {
        let (input, additional) = self.inputs.split_first()?;
        let mut request = CompileRequest::new(input, self.output.clone()?);
        request.additional_inputs = additional.to_vec();
        request.clip = self.clip.clone();
        request.scratch_dir = self.scratch_dir.clone();
        request.graph_id = self.graph_id.clone();
        request.country = self.country.clone();
        request.time_zone = self.time_zone.clone();
        request.memory = if self.low_memory {
            MemoryProfile::Low
        } else {
            MemoryProfile::Standard
        };
        request.threads = self.threads.map(NonZeroUsize::get);
        request.profiles = self.profiles.clone();
        request.stored_potentials = self.stored_potentials.clone();
        request.stored_turn_metrics = self.stored_turn_metrics.clone().unwrap_or_default();
        request.attribute_groups = self.attributes.unwrap_or_default();
        request.terrain = self.terrain.clone();
        request.package_format = self.package_format.unwrap_or_default();
        request.packed_edges = !self.unpacked_edges;
        if let Some(path) = &self.container {
            let spec = std::fs::read_to_string(path)
                .map_err(|error| format!("{}: {error}", path.display()))
                .and_then(|text| {
                    serde_json::from_str(&text)
                        .map_err(|error| format!("{}: {error}", path.display()))
                });
            match spec {
                Ok(spec) => request.container = Some(spec),
                Err(error) => return Some(Err(error)),
            }
        }
        Some(Ok(request))
    }
}

fn parse_attribute_groups(value: &str) -> Result<AttributeGroups, String> {
    value
        .split(',')
        .try_fold(AttributeGroups::NONE, |groups, name| {
            AttributeGroups::from_name(name)
                .map(|group| groups.union(group))
                .ok_or_else(|| {
                    format!(
                        "unknown attribute group `{name}` (all, none, or bicycle, truck, \
                     road-flags, lane-connectivity and elevation, comma-separated)"
                    )
                })
        })
}

fn parse_stored_potentials(value: &str) -> Result<StoredPotentials, String> {
    if value == "none" {
        return Ok(StoredPotentials::none());
    }
    value
        .split(',')
        .map(|item| match item {
            "topology" => Ok(StoredPotential::Set(StoredPotentialSet::Topology)),
            "all" => Ok(StoredPotential::Set(StoredPotentialSet::All)),
            profile => parse_profile(profile)
                .map(StoredPotential::Profile)
                .map_err(|_| {
                    format!(
                        "unknown stored potentials `{profile}` (none, or topology, all \
                         and profiles, comma-separated)"
                    )
                }),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(StoredPotentials)
}

fn parse_stored_turn_metrics(value: &str) -> Result<StoredTurnMetrics, String> {
    if value == "none" {
        return Ok(StoredTurnMetrics::default());
    }
    value
        .split(',')
        .map(parse_profile)
        .collect::<Result<Vec<_>, _>>()
        .map(StoredTurnMetrics)
}

fn parse_package_format(value: &str) -> Result<PackageFormat, String> {
    value
        .parse::<u32>()
        .ok()
        .and_then(PackageFormat::from_version)
        .ok_or_else(|| format!("unknown package format {value} (2 or 3)"))
}

pub(crate) fn run(args: CompileArgs) -> Result<(), Failure> {
    crate::purge_freed_memory_at_once();
    let cancel = CancelToken::new();
    cancel_on_signals(&cancel);
    if args.protocol {
        let source = args.request.as_deref().unwrap_or(Path::new("-"));
        return protocol::run(source, args.parent_stdin, &cancel);
    }
    let (request, warnings) = match (args.request_from_flags(), &args.request) {
        (Some(request), _) => (request?, Vec::new()),
        (None, Some(source)) => read_request(source)?,
        (None, None) => return Err(Failure::new("compile needs an input and -o, or --request")),
    };
    let started = Instant::now();
    let mut printer = ProgressPrinter::new(started);
    match compile(&request, &cancel, |progress| printer.print(progress)) {
        Ok(result) => {
            eprintln!("compiled in {:.1} s", started.elapsed().as_secs_f64());
            // Ways the input repeats or cuts short (also in the package's
            // quality reasons, `wayfarer info`).
            for reason in result.graph_manifest.quality.input_report.reasons() {
                eprintln!("warning: {reason}");
            }
            for warning in &result.input_warnings {
                eprintln!("warning: {warning}");
            }
            crate::query::print_result(&result, &warnings)
        }
        Err(error) => Err(failure_of(error)),
    }
}

pub(crate) fn failure_of(error: CompileError) -> Failure {
    let status = if error.is_cancelled() {
        CANCELLED_STATUS
    } else {
        1
    };
    Failure {
        message: error.to_string(),
        status,
    }
}

/// Reads a request from `source` (`-`: stdin): a `CompileRequest`, or the host
/// protocol's own request (deprecated: a warning goes to stderr).
pub(crate) fn read_request(source: &Path) -> Result<(CompileRequest, Vec<Warning>), Failure> {
    let bytes = if source == Path::new("-") {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|error| format!("Failed to read the compile request from stdin: {error}"))?;
        bytes
    } else {
        std::fs::read(source).map_err(|error| {
            format!(
                "Failed to read compile request {}: {error}",
                source.display()
            )
        })?
    };
    let parsed = protocol::parse_request(&bytes).map_err(|error| {
        Failure::new(format!(
            "Invalid compile request {}: {error}",
            source.display()
        ))
    })?;
    if parsed.deprecated {
        eprintln!("warning: {}", protocol::DEPRECATED_REQUEST);
    }
    for warning in &parsed.warnings {
        eprintln!(
            "warning: {} at `{}`: {}",
            source.display(),
            warning.path,
            warning.message
        );
    }
    Ok((parsed.request, parsed.warnings))
}

/// SIGINT and SIGTERM cancel the compile (it then removes its scratch and
/// partial files); a second signal, or a cancel that takes too long, exits at
/// once.
fn cancel_on_signals(cancel: &CancelToken) {
    let cancel = cancel.clone();
    let signals = AtomicUsize::new(0);
    // Without a handler (one is already set) the default behaviour stays.
    let _ = ctrlc::set_handler(move || {
        if signals.fetch_add(1, Ordering::Relaxed) == 0 {
            stop_soon(&cancel);
        } else {
            std::process::exit(CANCELLED_STATUS);
        }
    });
}

/// Cancels the compile, and exits if it has not stopped within 10 s (it polls
/// at least every second or so; cleanup is quick).
pub(crate) fn stop_soon(cancel: &CancelToken) {
    static WATCHDOG: Once = Once::new();
    cancel.cancel();
    WATCHDOG.call_once(|| {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(10));
            std::process::exit(CANCELLED_STATUS);
        });
    });
}

/// One stderr line per stage change, stage end, or quarter second.
struct ProgressPrinter {
    started: Instant,
    last_print: Option<Instant>,
    last_stage: Option<CompileStage>,
}

impl ProgressPrinter {
    fn new(started: Instant) -> Self {
        Self {
            started,
            last_print: None,
            last_stage: None,
        }
    }

    fn print(&mut self, progress: &CompileProgress) {
        let now = Instant::now();
        let due = self.last_stage != Some(progress.stage)
            || progress.stage_fraction == Some(1.0)
            || self
                .last_print
                .is_none_or(|last| now - last >= Duration::from_millis(250));
        if !due {
            return;
        }
        self.last_print = Some(now);
        self.last_stage = Some(progress.stage);
        eprintln!(
            "{:7.1} s {:3.0}% {} {}: {}",
            (now - self.started).as_secs_f64(),
            progress.overall * 100.0,
            progress.stage.as_str(),
            progress
                .stage_fraction
                .map(|fraction| format!("{:.0}%", fraction * 100.0))
                .unwrap_or_else(|| "-".into()),
            progress.message.as_deref().unwrap_or(""),
        );
    }
}
