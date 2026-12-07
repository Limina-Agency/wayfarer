//! Compiling a whole bundle (`docs/design/format-3.md`, section 6): split
//! the extract into the inputs of a container map's containers
//! ([`crate::split::split_by_map`]), compile the containers side by side as
//! far as a memory budget admits them, and write the bundle's manifest.

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use wayfarer_package::CancelToken;
use wayfarer_package::container_map::ContainerMap;
use wayfarer_package::format::PackageFile;

use crate::split::{SplitReport, split_by_map};
use crate::{CompileError, CompileRequest, ContainerSpec, compile};

/// Predicted peak bytes per byte of a container's input
/// (`c{index}.osm.pbf`), over [`PREDICTED_BASE_BYTES`]. The input is what a
/// compile reads: the halo, the ways through and every piece the map gives
/// the container, where the map's edge count is the container's own edges
/// only (Europe's ran up to 7 times low by it). Italy's and Poland's 39
/// containers, compiled alone with 4 threads, peaked at 0.42–1.10 times
/// this prediction, the highest a container with sea ferries.
const PREDICTED_BYTES_PER_INPUT_BYTE: u64 = 28;
/// Every compile's fixed share, in bytes.
const PREDICTED_BASE_BYTES: u64 = 256 << 20;

/// A bundle compile: every container of `map`, from `input`.
#[derive(Debug, Clone)]
pub struct BundleCompile {
    /// The OSM extract, holding every container of the map whole.
    pub input: PathBuf,
    /// The container map (`wayfarer partition`).
    pub map: PathBuf,
    /// Where the packages (`c{index}.mrt`) and `manifest.json` go.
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
    let text = std::fs::read_to_string(&job.map).map_err(|error| {
        invalid(format!(
            "cannot read the container map {:?}: {error}",
            job.map
        ))
    })?;
    let map = ContainerMap::from_json(&text)
        .map_err(|error| invalid(format!("the container map: {error}")))?;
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
            let split =
                split_by_map(&job.input, &map, job.halo_m, &inputs, job.threads).map_err(failed)?;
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
    let results: Mutex<Vec<Option<BundleContainerReport>>> = Mutex::new(vec![None; count]);
    let map_path = std::fs::canonicalize(&job.map)
        .map_err(|error| failed(format!("{}: {error}", job.map.display())))?;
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
                        &map_path,
                        &inputs,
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
                        Ok(report) => {
                            on_event(&format!(
                                "container {at} compiled in {:.1} s",
                                report.ms as f64 / 1e3
                            ));
                            results.lock().expect("the results")[at] = Some(report);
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
    let containers: Vec<BundleContainerReport> = results
        .into_inner()
        .expect("the results")
        .into_iter()
        .map(|report| report.expect("every container compiled"))
        .collect();
    let compile_ms = compiled_at.elapsed().as_millis();

    let manifested_at = Instant::now();
    on_event("writing the manifest");
    let files = containers
        .iter()
        .map(|container| {
            PackageFile::open(&container.package)
                .map_err(|error| failed(format!("{}: {error}", container.package.display())))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let names: Vec<String> = (0..count).map(|at| format!("c{at}.mrt")).collect();
    let regions: Vec<(String, &PackageFile)> = names.iter().cloned().zip(files.iter()).collect();
    let manifest = wayfarer_package::bundle::Manifest::new(&regions)
        .map_err(|error| failed(error.to_string()))?;
    let unmatched_portals = unmatched_portals(&files);
    let manifest_path = job.out_dir.join("manifest.json");
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|error| failed(format!("Failed to encode the manifest: {error}")))?;
    write_replacing(&manifest_path, (text + "\n").as_bytes())
        .map_err(|error| failed(format!("{}: {error}", manifest_path.display())))?;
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
                view.edge_target[edge.edge as usize],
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

fn compile_container(
    job: &BundleCompile,
    map_path: &Path,
    inputs: &Path,
    at: usize,
    threads: usize,
    (input_bytes, predicted_peak_bytes): (u64, u64),
    cancel: &CancelToken,
) -> Result<BundleContainerReport, CompileError> {
    let started = Instant::now();
    let package = job.out_dir.join(format!("c{at}.mrt"));
    let mut spec = ContainerSpec::from_map(map_path, at as u32);
    spec.halo_m = job.halo_m;
    let mut request = CompileRequest::new(inputs.join(format!("c{at}.osm.pbf")), &package)
        .graph_id(format!("c{at}"))
        .threads(threads)
        .container(spec);
    if let Some(country) = &job.country {
        request = request.country(country.clone());
    }
    let result = compile(&request, cancel, |_| {})?;
    let cut = result.report.container.clone().unwrap_or_default();
    Ok(BundleContainerReport {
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
    })
}

fn write_replacing(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, path)
}
