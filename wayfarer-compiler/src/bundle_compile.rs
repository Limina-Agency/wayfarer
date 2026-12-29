//! Compiling a whole bundle (`docs/design/format-3.md`, section 6): split
//! the extract into the inputs of a container map's containers
//! ([`crate::split::split_by_map`]), compile the containers side by side as
//! far as a memory budget admits them, and write the bundle's manifest.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use wayfarer_package::CancelToken;
use wayfarer_package::container_map::ContainerMap;
use wayfarer_package::format::{PackageFile, PackageValidation, trust_token};

use crate::api::{compile_with_map, read_map};
use crate::split::{SplitReport, split_by_map, split_by_map_from_roads};
use crate::{CompileError, CompileRequest, ContainerSpec};

/// Predicted peak bytes per byte of a container's input
/// (`c{index}.osm.pbf`), over [`PREDICTED_BASE_BYTES`]. The input is what a
/// compile reads: the halo, the ways through and every piece the map gives
/// the container, where the map's edge count is the container's own edges
/// only (Europe's ran up to 7 times low by it). Europe's 297 containers
/// (inputs of 9–60 MB), compiled alone with 4 threads, peaked at 0.58–1.04
/// times this prediction, half of them under 0.71. A compile with 1 or 2
/// threads takes less; one with 8 or more can take more, but gets them only
/// where the budget admits few compiles for the threads there are.
const PREDICTED_BYTES_PER_INPUT_BYTE: u64 = 16;
/// Every compile's fixed share, in bytes.
const PREDICTED_BASE_BYTES: u64 = 128 << 20;

/// A bundle compile: every container of `map`, from `input`.
#[derive(Debug, Clone)]
pub struct BundleCompile {
    /// The OSM extract, holding every container of the map whole.
    pub input: PathBuf,
    /// The container map (`wayfarer partition`).
    pub map: PathBuf,
    /// Where the packages (`c{index}.mrt`) and `manifest.json` go. The
    /// packages are compiled into a staging directory inside it and moved
    /// into place only once every one compiled, then the manifest: a bundle
    /// already there stays whole if the compile fails or is cancelled.
    pub out_dir: PathBuf,
    /// The halo each container's input gets around its cells, in
    /// metres.
    pub halo_m: u32,
    /// Threads in all.
    pub threads: usize,
    /// The predicted peak memory the compiles running at once may add up
    /// to, in bytes; one compile always runs.
    pub memory_budget: u64,
    pub country: Option<String>,
    /// Keep the split inputs (`inputs/c{index}.osm.pbf`) afterwards;
    /// otherwise each goes once its container compiled.
    pub keep_inputs: bool,
    /// Inputs [`split_by_map`] already wrote for the same map and halo
    /// (`c{index}.osm.pbf`): compiled as they are and kept, `input` unread.
    /// A continent's extract can then be removed before the compiles.
    pub split_inputs: Option<PathBuf>,
    /// The road extract a partition of `input` kept
    /// (`PbfPartitionOptions::keep_roads`): the split reads it instead of
    /// the ways and the node locations ([`split_by_map_from_roads`]). Its
    /// files stay.
    pub roads: Option<PathBuf>,
}

/// What [`compile_bundle`] made.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleCompileReport {
    pub manifest: PathBuf,
    pub split: SplitReport,
    pub containers: Vec<BundleContainerReport>,
    /// The most compiles that ran at once, and the threads each got.
    pub concurrency: usize,
    pub threads_per_compile: usize,
    pub split_ms: u128,
    pub compile_ms: u128,
    pub manifest_ms: u128,
    /// Leaving portal edges no other container lists as entering, the
    /// first [`UNMATCHED_LISTED`] of them.
    pub unmatched_portals: Vec<UnmatchedPortal>,
}

/// The most unmatched portal edges [`BundleCompileReport`] lists.
pub const UNMATCHED_LISTED: usize = 200;

/// A leaving portal edge no other container lists as entering.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnmatchedPortal {
    /// The container leaving and the one its stub names.
    pub container: usize,
    pub neighbour: usize,
    pub way_id: i64,
    pub from_node: i64,
    pub to_node: i64,
    pub from_e7: (i32, i32),
    pub to_e7: (i32, i32),
    /// Whether the neighbour holds nodes with the edge's OSM ids, and its
    /// edges for the reference.
    pub neighbour_has_from: bool,
    pub neighbour_has_to: bool,
    pub neighbour_edges: usize,
}

/// One container's compile ([`BundleCompileReport`]).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleContainerReport {
    pub package: PathBuf,
    /// The bytes of the container's input, which its predicted peak memory
    /// is made from ([`predicted_peak_bytes`]).
    pub input_bytes: u64,
    pub predicted_peak_bytes: u64,
    pub node_count: u64,
    pub edge_count: u64,
    pub owned_node_count: usize,
    pub neighbour_count: usize,
    pub portal_edges_entering: usize,
    pub portal_edges_leaving: usize,
    pub byte_len: u64,
    pub ms: u128,
}

/// A container's predicted peak memory, from the bytes of its input.
pub fn predicted_peak_bytes(input_bytes: u64) -> u64 {
    PREDICTED_BASE_BYTES + input_bytes.saturating_mul(PREDICTED_BYTES_PER_INPUT_BYTE)
}

/// Splits, compiles every container and writes the manifest (see the module
/// docs). `on_event` hears a line per step.
///
/// The packages are compiled into a staging directory of this compile's own
/// in `out_dir` and moved into place, then the manifest, only once every
/// container compiled and the manifest was made: until then the bundle
/// already in `out_dir`, if any, is untouched, so a failure or a cancel
/// leaves it whole. A crash while the files are being moved (a few renames)
/// can still leave a manifest whose packages changed, which
/// opening the bundle reports.
pub fn compile_bundle(
    job: &BundleCompile,
    cancel: &CancelToken,
    on_event: &(dyn Fn(&str) + Sync),
) -> Result<BundleCompileReport, CompileError> {
    let invalid = |message: String| CompileError::InvalidRequest(message);
    let failed = |message: String| CompileError::Failed(message);
    if job.threads == 0 {
        return Err(invalid("a bundle compile needs a thread".into()));
    }
    let map = Arc::new(read_map(&job.map)?);
    if map.containers.len() < 2 {
        return Err(invalid(
            "the container map has fewer than two containers".into(),
        ));
    }
    std::fs::create_dir_all(&job.out_dir)
        .map_err(|error| failed(format!("{}: {error}", job.out_dir.display())))?;

    let started = Instant::now();
    let (inputs, split, remove_inputs) = match &job.split_inputs {
        Some(inputs) => (inputs.clone(), SplitReport::default(), false),
        None => {
            on_event("splitting the input");
            let inputs = job.out_dir.join("inputs");
            let split = match &job.roads {
                Some(roads) => split_by_map_from_roads(
                    &job.input,
                    &map,
                    job.halo_m,
                    &inputs,
                    job.threads,
                    roads,
                    &|_| {},
                ),
                None => split_by_map(&job.input, &map, job.halo_m, &inputs, job.threads),
            }
            .map_err(failed)?;
            (inputs, split, !job.keep_inputs)
        }
    };
    let split_ms = started.elapsed().as_millis();
    if cancel.is_cancelled() {
        return Err(CompileError::Cancelled);
    }

    let compiled_at = Instant::now();
    let count = map.containers.len();
    let input_bytes: Vec<u64> = (0..count)
        .map(|at| {
            let input = inputs.join(format!("c{at}.osm.pbf"));
            std::fs::metadata(&input)
                .map(|metadata| metadata.len())
                .map_err(|error| failed(format!("{}: {error}", input.display())))
        })
        .collect::<Result<_, _>>()?;
    let predicted: Vec<u64> = input_bytes
        .iter()
        .map(|bytes| predicted_peak_bytes(*bytes))
        .collect();
    // Biggest first, so the small ones fill in at the end.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|at| (std::cmp::Reverse(predicted[*at]), *at));
    let mut sorted = predicted.clone();
    sorted.sort_unstable();
    let typical = sorted[count / 2].max(1);
    let workers = ((job.memory_budget / typical) as usize).clamp(1, count.min(job.threads));
    let threads_per_compile = (job.threads / workers).max(1);
    struct Queue {
        next: usize,
        running_bytes: u64,
        running: usize,
        most: usize,
        failed: Option<CompileError>,
    }
    let queue = Mutex::new(Queue {
        next: 0,
        running_bytes: 0,
        running: 0,
        most: 0,
        failed: None,
    });
    let changed = Condvar::new();
    let results: Mutex<Vec<Option<(BundleContainerReport, PackageValidation)>>> =
        Mutex::new(vec![None; count]);
    let staging = Staging::create(&job.out_dir).map_err(failed)?;
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let at = {
                        let mut state = queue.lock().expect("the queue");
                        loop {
                            if state.next >= count || state.failed.is_some() {
                                return;
                            }
                            let at = order[state.next];
                            if state.running == 0
                                || state.running_bytes + predicted[at] <= job.memory_budget
                            {
                                state.next += 1;
                                state.running += 1;
                                state.running_bytes += predicted[at];
                                state.most = state.most.max(state.running);
                                break at;
                            }
                            state = changed.wait(state).expect("the queue");
                        }
                    };
                    on_event(&format!("compiling container {at}"));
                    let outcome = compile_container(
                        job,
                        &map,
                        (&staging.dir, &inputs),
                        at,
                        threads_per_compile,
                        (input_bytes[at], predicted[at]),
                        cancel,
                    );
                    if remove_inputs && outcome.is_ok() {
                        let _ = std::fs::remove_file(inputs.join(format!("c{at}.osm.pbf")));
                    }
                    let mut state = queue.lock().expect("the queue");
                    state.running -= 1;
                    state.running_bytes -= predicted[at];
                    match outcome {
                        Ok((report, validation)) => {
                            on_event(&format!(
                                "container {at} compiled in {:.1} s",
                                report.ms as f64 / 1e3
                            ));
                            results.lock().expect("the results")[at] = Some((report, validation));
                        }
                        Err(error) => {
                            state.failed.get_or_insert(error);
                        }
                    }
                    changed.notify_all();
                }
            });
        }
    });
    let state = queue.into_inner().expect("the queue");
    if let Some(error) = state.failed {
        return Err(error);
    }
    let (containers, validations): (Vec<BundleContainerReport>, Vec<PackageValidation>) = results
        .into_inner()
        .expect("the results")
        .into_iter()
        .map(|result| result.expect("every container compiled"))
        .unzip();
    let compile_ms = compiled_at.elapsed().as_millis();

    let manifested_at = Instant::now();
    on_event("writing the manifest");
    let names: Vec<String> = (0..count).map(|at| format!("c{at}.mrt")).collect();
    let files = names
        .iter()
        .zip(&validations)
        .map(|(name, validation)| {
            let staged = staging.dir.join(name);
            PackageFile::open_deferred(&staged, validation)
                .map_err(|error| failed(format!("{}: {error}", staged.display())))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let regions: Vec<(String, &PackageFile)> = names.iter().cloned().zip(files.iter()).collect();
    let manifest = wayfarer_package::bundle::Manifest::new(&regions)
        .map_err(|error| failed(error.to_string()))?;
    let unmatched_portals = unmatched_portals(&files);
    drop(regions);
    drop(files);
    let manifest_path = job.out_dir.join("manifest.json");
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|error| failed(format!("Failed to encode the manifest: {error}")))?;
    let staged_manifest = staging.dir.join("manifest.json");
    // Synced through the handle that wrote it: Windows refuses to flush a
    // file opened only for reading.
    std::fs::File::create(&staged_manifest)
        .and_then(|mut file| {
            std::io::Write::write_all(&mut file, (text + "\n").as_bytes())?;
            file.sync_all()
        })
        .map_err(|error| failed(format!("{}: {error}", staged_manifest.display())))?;
    // The last moment a cancel leaves the bundle in `out_dir` as it was.
    if cancel.is_cancelled() {
        return Err(CompileError::Cancelled);
    }
    on_event("moving the bundle into place");
    for name in &names {
        let path = job.out_dir.join(name);
        PackageFile::move_into_place(&staging.dir.join(name), &path)
            .map_err(|error| failed(format!("{}: {error}", path.display())))?;
    }
    std::fs::rename(&staged_manifest, &manifest_path)
        .map_err(|error| failed(format!("{}: {error}", manifest_path.display())))?;
    drop(staging);
    if remove_inputs {
        let _ = std::fs::remove_dir_all(&inputs);
    }
    Ok(BundleCompileReport {
        manifest: manifest_path,
        split,
        containers,
        concurrency: state.most,
        threads_per_compile,
        split_ms,
        compile_ms,
        manifest_ms: manifested_at.elapsed().as_millis(),
        unmatched_portals,
    })
}

/// The leaving portal edges of `files` (one bundle's containers, by index)
/// that no other container lists as entering.
fn unmatched_portals(files: &[PackageFile]) -> Vec<UnmatchedPortal> {
    let views: Vec<_> = files.iter().map(PackageFile::view).collect();
    let mut entering = rustc_hash::FxHashSet::default();
    for view in &views {
        let (into, _) = view.portal_sides();
        entering.extend(into.iter().map(|index| view.portal_ref(*index as usize)));
    }
    let by_id: rustc_hash::FxHashMap<[u8; 16], usize> = files
        .iter()
        .enumerate()
        .filter_map(|(at, file)| file.region_info().map(|info| (info.region_id, at)))
        .collect();
    let mut found = Vec::new();
    for (at, view) in views.iter().enumerate() {
        let neighbours = files[at].region_neighbours().unwrap_or_default();
        let (_, leaving) = view.portal_sides();
        for index in leaving {
            let reference = view.portal_ref(index as usize);
            if entering.contains(&reference) {
                continue;
            }
            let edge = view.portal_edge(index as usize);
            let neighbour = neighbours
                .get(edge.neighbour as usize)
                .and_then(|neighbour| by_id.get(&neighbour.region_id).copied())
                .unwrap_or(usize::MAX);
            let other = views.get(neighbour);
            let (source, target) = (
                view.edge_source(edge.edge as usize),
                view.edge_target(edge.edge as usize),
            );
            found.push(UnmatchedPortal {
                container: at,
                neighbour,
                way_id: reference.way_id,
                from_node: reference.from_node,
                to_node: reference.to_node,
                from_e7: view.node_e7(source),
                to_e7: view.node_e7(target),
                neighbour_has_from: other
                    .is_some_and(|other| !other.nodes_with_osm_id(reference.from_node).is_empty()),
                neighbour_has_to: other
                    .is_some_and(|other| !other.nodes_with_osm_id(reference.to_node).is_empty()),
                neighbour_edges: other
                    .map_or(0, |other| other.edges_of_portal_ref(reference).len()),
            });
            if found.len() == UNMATCHED_LISTED {
                return found;
            }
        }
    }
    found
}

/// The directory a bundle compile's packages and manifest are compiled into
/// before they are moved into `out_dir`: `.staging-<process>-<n>`, one of
/// this compile's own. Removed with whatever is left in it when dropped.
struct Staging {
    dir: PathBuf,
}

impl Staging {
    fn create(out_dir: &Path) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let dir = out_dir.join(format!(
                ".staging-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir }),
                // Left by a crashed process with the same id.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("{}: {error}", dir.display())),
            }
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Compiles container `at` into `staging`; the report names the package's
/// place in `out_dir`. The compile checked the package it wrote, so the
/// validation returned lets the manifest open it without reading it all again
/// (a continent's packages are tens of gigabytes, long out of the page cache).
fn compile_container(
    job: &BundleCompile,
    map: &Arc<ContainerMap>,
    (staging, inputs): (&Path, &Path),
    at: usize,
    threads: usize,
    (input_bytes, predicted_peak_bytes): (u64, u64),
    cancel: &CancelToken,
) -> Result<(BundleContainerReport, PackageValidation), CompileError> {
    let started = Instant::now();
    let package = job.out_dir.join(format!("c{at}.mrt"));
    let mut spec = ContainerSpec::from_map(&job.map, at as u32);
    spec.halo_m = job.halo_m;
    let staged = staging.join(format!("c{at}.mrt"));
    let mut request = CompileRequest::new(inputs.join(format!("c{at}.osm.pbf")), &staged)
        .graph_id(format!("c{at}"))
        .threads(threads)
        .container(spec);
    if let Some(country) = &job.country {
        request = request.country(country.clone());
    }
    let result = compile_with_map(&request, map, cancel)?;
    let validation = std::fs::metadata(&staged)
        .ok()
        .and_then(|stamp| trust_token(&result.content_hash, &stamp))
        .map_or(PackageValidation::Full, PackageValidation::Trusted);
    let cut = result.report.container.clone().unwrap_or_default();
    let report = BundleContainerReport {
        package,
        input_bytes,
        predicted_peak_bytes,
        node_count: result.node_count,
        edge_count: result.edge_count,
        owned_node_count: cut.owned_node_count,
        neighbour_count: cut.neighbour_count,
        portal_edges_entering: cut.portal_edges_entering,
        portal_edges_leaving: cut.portal_edges_leaving,
        byte_len: result.byte_len,
        ms: started.elapsed().as_millis(),
    };
    Ok((report, validation))
}
