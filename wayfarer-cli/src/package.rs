//! `wayfarer info` and `wayfarer verify`: a package's description and its
//! checksums, as JSON on stdout. `wayfarer virtual-seam`: a package cut into
//! a region and the stubs of a virtual neighbour along its own dissection.
//! `wayfarer match-portals`: how two neighbouring containers' portal edges
//! agree. `wayfarer bundle`: a bundle's manifest. `wayfarer partition`: a
//! container map cut along a package's own dissection, or an extract's road
//! skeleton.

use std::path::PathBuf;

use clap::Args;
use serde_json::json;
use wayfarer_package::format::{
    MIN_READ_FORMAT_VERSION, PackageFile, ROUTING_PACKAGE_FORMAT_VERSION,
};
use wayfarer_package::region;

use crate::{Failure, print_json};

/// Print a package's format, costing model, counts and dataset hash as JSON.
#[derive(Debug, Args)]
pub(crate) struct InfoArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
}

/// Check every section of a package against its checksum; print the sections
/// as JSON.
#[derive(Debug, Args)]
pub(crate) struct VerifyArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
}

/// Cut a package (format 3) into a region and a virtual neighbour along the
/// first cut of its own dissection: the nodes on one side stay the
/// region's, the others become stubs, and the edges between them portal
/// edges. The package keeps every node and edge and routes as before; this
/// exercises the region sections before bundles compile real halos.
#[derive(Debug, Args)]
pub(crate) struct VirtualSeamArgs {
    /// The routing package.
    #[arg(value_name = "routing.mrt")]
    package: PathBuf,
    /// Where to write the region (replaced only by a complete one).
    #[arg(short, long, value_name = "region.mrt")]
    output: PathBuf,
    /// Which child of the dissection's root the region owns, in rank order.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=1))]
    side: u8,
}

/// Compare two neighbouring containers' portal edges (format 3, compiled
/// with `--container`): print as JSON how many both hold in opposite
/// directions (matched), in the same direction (a cut they disagree on), and
/// how many only one holds. Exits 1 unless every portal edge matches.
#[derive(Debug, Args)]
pub(crate) struct MatchPortalsArgs {
    /// One container.
    #[arg(value_name = "first.mrt")]
    first: PathBuf,
    /// Its neighbour.
    #[arg(value_name = "second.mrt")]
    second: PathBuf,
}

/// Cut a dataset into the containers of a bundle and write the container
/// map that `--container '{"map": ..., "container": N}'` and
/// `compile-bundle` compile each one by. The dataset is a package (format
/// 3, compiled whole), cut along its own dissection, or an OpenStreetMap
/// extract (`.pbf`), cut along the dissection of its road skeleton without
/// compiling it. Prints the containers and the cut as JSON.
#[derive(Debug, Args)]
pub(crate) struct PartitionArgs {
    /// The routing package, or the extract.
    #[arg(value_name = "routing.mrt|input.osm.pbf")]
    package: PathBuf,
    /// Where to write the map (replaced only by a complete one).
    #[arg(short, long, value_name = "map.json")]
    output: PathBuf,
    /// The most edges a container holds, unless one dissection cell bigger
    /// than this can't be split.
    #[arg(long, value_name = "N", default_value_t = 2_000_000)]
    container_edges: u64,
    /// Threads for an extract (default: all).
    #[arg(long, value_name = "N")]
    threads: Option<std::num::NonZeroUsize>,
    /// For an extract: a road skeleton of more edges is first cut into
    /// parts of about this many, each dissected on its own.
    #[arg(long, value_name = "N", default_value_t = wayfarer_compiler::partition_pbf::DEFAULT_PART_EDGES)]
    part_edges: u64,
    /// For an extract: road nodes located per pass over its ways (default:
    /// as many as six tenths of the memory available holds). When they all
    /// fit in one pass, one read of its nodes holds them in memory, about 20
    /// bytes each; otherwise its nodes are read once into a file of the road
    /// nodes' locations and each pass takes about 10 bytes a node.
    #[arg(long, value_name = "N")]
    nodes_per_pass: Option<usize>,
    /// For an extract: where its refs' locations are kept while it is cut,
    /// 8 bytes per ref, and its other road nodes' after (default: the map's
    /// directory).
    #[arg(long, value_name = "DIR")]
    temp_dir: Option<PathBuf>,
    /// For an extract: the coarse grid's side for the cut into parts, in
    /// 1e-7 degrees.
    #[arg(long, value_name = "E7", default_value_t = wayfarer_compiler::partition_pbf::COARSE_CELL_E7)]
    coarse_cell_e7: i32,
    /// For an extract: keep its road ways (with their tags and relations),
    /// road node ids, refs' locations and tagged road nodes in DIR for
    /// `wayfarer split --roads DIR` or `compile-bundle --roads DIR`, which
    /// then don't read the extract again. About 15 bytes per way ref (Poland:
    /// 0.75 GB, Europe: about 15 GB); the refs' locations are written there
    /// instead of in the temporary directory. Remove DIR once split.
    #[arg(long, value_name = "DIR")]
    keep_roads: Option<PathBuf>,
}

/// Write a bundle's manifest: its regions (containers compiled with
/// `--container`, of one bundle), their ids and hashes, and per column with
/// portal bounds how their portal edges matched. Region paths are stored
/// relative to the manifest's directory.
#[derive(Debug, Args)]
pub(crate) struct BundleArgs {
    /// The regions.
    #[arg(value_name = "region.mrt", required = true)]
    regions: Vec<PathBuf>,
    /// Where to write the manifest.
    #[arg(short, long, value_name = "manifest.json")]
    output: PathBuf,
}

pub(crate) fn bundle(args: BundleArgs) -> Result<(), Failure> {
    let base = args
        .output
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let base = std::fs::canonicalize(if base.as_os_str().is_empty() {
        std::path::Path::new(".")
    } else {
        &base
    })
    .map_err(|error| Failure::new(format!("{}: {error}", args.output.display())))?;
    let mut files = Vec::new();
    for path in &args.regions {
        let file = PackageFile::open(path)
            .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
        let full = std::fs::canonicalize(path)
            .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
        let relative = full
            .strip_prefix(&base)
            .map(std::path::Path::to_path_buf)
            .unwrap_or(full);
        files.push((relative.to_string_lossy().replace('\\', "/"), file));
    }
    let regions: Vec<(String, &PackageFile)> = files
        .iter()
        .map(|(path, file)| (path.clone(), file))
        .collect();
    let manifest = wayfarer_package::bundle::Manifest::new(&regions)
        .map_err(|error| Failure::new(error.to_string()))?;
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|error| Failure::new(format!("Failed to encode the manifest: {error}")))?;
    wayfarer_package::temp_file::write(&args.output, (text + "\n").as_bytes(), "partial")
        .map_err(|error| Failure::new(format!("{}: {error}", args.output.display())))?;
    print_json(&manifest)
}

pub(crate) fn partition(args: PartitionArgs) -> Result<(), Failure> {
    let path = &args.package;
    if path.extension().is_some_and(|extension| extension == "pbf") {
        return partition_extract(&args);
    }
    if args.keep_roads.is_some() {
        return Err(Failure::new(
            "--keep-roads keeps an extract's roads: partition the extract (.pbf)",
        ));
    }
    let package = PackageFile::open(path)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    let (map, report) = wayfarer_package::container_map::partition(&package, args.container_edges)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    let output = &args.output;
    wayfarer_package::temp_file::write(output, map.to_json().as_bytes(), "partial")
        .map_err(|error| Failure::new(format!("{}: {error}", output.display())))?;
    print_json(&json!({
        "bundleId": map.bundle_id,
        "containerCount": map.containers.len(),
        "containers": map.containers.iter().map(|container| json!({
            "regionId": container.region_id,
            "nodeCount": container.node_count,
            "edgeCount": container.edge_count,
            "extentE7": container.extent_e7,
            "neighbours": container.neighbours,
        })).collect::<Vec<_>>(),
        "cutPairCount": report.cut_pairs,
        "cellRunCount": map.cells.len(),
        "exceptionCount": map.exceptions.len(),
        "occupiedCellCount": report.occupied_cells,
        "mixedCellCount": report.mixed_cells,
        "dissectionCells": report.cells,
        "merged": report.merged,
        "filledNodeCount": report.filled_nodes,
        "movedNodeCount": report.moved_nodes,
        "cutWithoutOsmNode": report.cut_without_osm_node,
    }))
}

fn partition_extract(args: &PartitionArgs) -> Result<(), Failure> {
    let mut options =
        wayfarer_compiler::partition_pbf::PbfPartitionOptions::new(args.container_edges);
    if let Some(threads) = args.threads {
        options.threads = threads.get();
    }
    options.part_edges = args.part_edges;
    options.nodes_per_pass = args.nodes_per_pass;
    options.coarse_cell_e7 = args.coarse_cell_e7;
    options.keep_roads = args.keep_roads.clone();
    options.temp_dir = args
        .temp_dir
        .clone()
        .unwrap_or_else(|| match args.output.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        });
    let started = std::time::Instant::now();
    let (map, report) = wayfarer_compiler::partition_pbf::partition_pbf(
        &args.package,
        &options,
        &wayfarer_package::CancelToken::new(),
        &|line| eprintln!("{:8.1} s  {line}", started.elapsed().as_secs_f64()),
    )
    .map_err(|error| Failure::new(format!("{}: {error}", args.package.display())))?;
    let output = &args.output;
    wayfarer_package::temp_file::write(output, map.to_json().as_bytes(), "partial")
        .map_err(|error| Failure::new(format!("{}: {error}", output.display())))?;
    print_json(&json!({
        "bundleId": map.bundle_id,
        "containerCount": map.containers.len(),
        "containers": map.containers.iter().map(|container| json!({
            "regionId": container.region_id,
            "nodeCount": container.node_count,
            "edgeCount": container.edge_count,
            "extentE7": container.extent_e7,
            "neighbours": container.neighbours,
        })).collect::<Vec<_>>(),
        "report": report,
    }))
}

pub(crate) fn match_portals(args: MatchPortalsArgs) -> Result<(), Failure> {
    let open = |path: &PathBuf| {
        PackageFile::open(path)
            .map_err(|error| Failure::new(format!("{}: {error}", path.display())))
    };
    let (first, second) = (open(&args.first)?, open(&args.second)?);
    let (first_view, second_view) = (first.view(), second.view());
    let found = region::match_portals(&first_view, &second_view);
    print_json(&json!({
        "firstPortalEdgeCount": first_view.portal_edge_count(),
        "secondPortalEdgeCount": second_view.portal_edge_count(),
        "matched": found.matched,
        "sameDirection": found.same_direction,
        "onlyFirst": found.only_first,
        "onlySecond": found.only_second,
    }))?;
    if found.same_direction + found.only_first + found.only_second == 0 {
        Ok(())
    } else {
        Err(Failure::new("the containers' portal edges don't match"))
    }
}

pub(crate) fn virtual_seam(args: VirtualSeamArgs) -> Result<(), Failure> {
    let path = &args.package;
    let package = PackageFile::open(path)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    let bytes = region::virtual_seam(&package, usize::from(args.side))
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    drop(package);
    let output = &args.output;
    wayfarer_package::temp_file::write(output, &bytes, "partial")
        .map_err(|error| Failure::new(format!("{}: {error}", output.display())))?;
    let region = PackageFile::open(output)
        .map_err(|error| Failure::new(format!("{}: {error}", output.display())))?;
    let view = region.view();
    let stubs = (0..view.node_count as u32)
        .filter(|node| view.is_stub(*node))
        .count();
    print_json(&json!({
        "path": output,
        "byteLen": region.byte_len(),
        "datasetHash": region.dataset_hash(),
        "side": args.side,
        "ownedNodeCount": view.node_count - stubs,
        "stubNodeCount": stubs,
        "portalEdgeCount": view.portal_edge_count(),
    }))
}

pub(crate) fn info(args: InfoArgs) -> Result<(), Failure> {
    let path = &args.package;
    let package = PackageFile::open(path)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    let metadata = package.metadata();
    let counts = package.counts();
    let mut info = json!({
        "formatVersion": package.format_version(),
        "readableFormats": (MIN_READ_FORMAT_VERSION..=ROUTING_PACKAGE_FORMAT_VERSION).collect::<Vec<_>>(),
        "costingModelVersion": metadata.costing_model_version,
        "graphId": metadata.graph_id,
        "countryCode": metadata.country_code,
        "timeZone": package.time_zone_rule(),
        "datasetHash": package.dataset_hash(),
        "contentHash": package.content_hash(),
        "byteLen": package.byte_len(),
        "nodeCount": counts.node_count,
        "edgeCount": counts.edge_count,
        "sharedInfoCount": counts.shared_info_count,
        "profileColumnCount": counts.column_count,
        "attributeGroups": package.params().attribute_groups.names(),
        "quality": {
            "status": metadata.quality.status,
            "reasons": metadata.quality.reasons,
        },
        "unknownSections": package.unknown_sections().iter().map(|section| json!({
            "id": section.id,
            "param": section.param,
            "byteLen": section.byte_len,
        })).collect::<Vec<_>>(),
    });
    // The terrain the `elevation` group was sampled from.
    if let Some(elevation) = &metadata.elevation {
        info["elevation"] = json!(elevation);
    }
    // Format 3 states the package's region (a stand-alone package is a
    // bundle of one).
    if let Some(region) = package.region_info() {
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let [min_lat, min_lng, max_lat, max_lng] = region.extent_e7;
        info["region"] = json!({
            "regionId": hex(&region.region_id),
            "bundleId": hex(&region.bundle_id),
            "extentE7": {
                "minLat": min_lat,
                "minLng": min_lng,
                "maxLat": max_lat,
                "maxLng": max_lng,
            },
            "boundaryHash": hex(&region.boundary_hash),
            "haloM": region.halo_m,
            "cutRule": region.cut_rule,
            "cutParam": region.cut_param,
            "flags": region.flags,
        });
        if package.has_section(wayfarer_package::format::Section::NodeOwner) {
            let view = package.view();
            let stubs = (0..view.node_count as u32)
                .filter(|node| view.is_stub(*node))
                .count();
            let entering = (0..view.portal_edge_count())
                .filter(|index| view.portal_edge(*index).entering())
                .count();
            info["region"]["stubNodeCount"] = json!(stubs);
            info["region"]["portalEdges"] = json!({
                "entering": entering,
                "leaving": view.portal_edge_count() - entering,
            });
            info["region"]["portalBoundColumns"] = json!(
                (0..32)
                    .filter(|column| view.portal_bound_columns & (1 << column) != 0)
                    .collect::<Vec<_>>()
            );
            info["region"]["neighbours"] = json!(
                package
                    .region_neighbours()
                    .unwrap_or_default()
                    .iter()
                    .map(|neighbour| json!({
                        "regionId": hex(&neighbour.region_id),
                        "identityHash": hex(&neighbour.identity_hash),
                        "portalCount": neighbour.portal_count,
                        "unmatchedCount": neighbour.unmatched_count,
                    }))
                    .collect::<Vec<_>>()
            );
        }
    }
    // The cell directory, per level: how many cells and top runs, and the
    // node counts of the cells.
    if let Some(directory) = package.cell_directory() {
        let levels = (0..directory.level_count())
            .map(|level| {
                let entries = directory.level(level);
                let cell_nodes = (0..entries.len())
                    .filter(|index| entries[*index].is_cell())
                    .map(|index| {
                        let nodes = directory.ranges(level, index).nodes;
                        nodes.end - nodes.start
                    })
                    .collect::<Vec<_>>();
                json!({
                    "level": level,
                    "cells": cell_nodes.len(),
                    "topRuns": entries.len() - cell_nodes.len(),
                    "cellNodes": cell_nodes.iter().sum::<u64>(),
                    "largestCellNodes": cell_nodes.iter().max().copied().unwrap_or(0),
                })
            })
            .collect::<Vec<_>>();
        info["cellDirectory"] = json!({ "levels": levels });
    }
    print_json(&info)
}

pub(crate) fn verify(args: VerifyArgs) -> Result<(), Failure> {
    let path = &args.package;
    let verification = wayfarer::RoutingPackage::verify(path)
        .map_err(|error| Failure::new(format!("{}: {error}", path.display())))?;
    print_json(&json!({
        "datasetHash": verification.dataset_hash,
        "contentHash": verification.content_hash,
        "byteLen": verification.byte_len,
        "trustToken": verification.trust_token,
        "sections": verification.sections.iter().map(|section| json!({
            "name": section.name,
            "id": section.id,
            "byteLen": section.byte_len,
            "blake3": section.blake3_hex,
        })).collect::<Vec<_>>(),
    }))
}
