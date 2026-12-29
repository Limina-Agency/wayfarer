//! Format 3's section table and profile slots (`docs/design/format-3.md`,
//! sections 2 to 5 and 7): a format-3 compile routes as format 2 does, the
//! identity and content hashes, the slot table and u16 masks, versioned
//! attribute-class records, the region info and OSM node ids, rank
//! numbering and the cell tree, the wide offsets and the lattice request
//! grid, a region's stubs and portals (a virtual seam), and the checks
//! against hostile packages.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use wayfarer::{
    GeoPoint, MobilityProfile, RouteMatrixRequest, RoutePackageMemoryProfile, RouteRequest,
    RoutingEngine, RoutingPackage,
};
use wayfarer_compiler::{
    AttributeGroups, CancelToken, CompileRequest, StoredPotentials, StoredTurnMetrics, compile,
};
use wayfarer_package::cch_order::{CELL_TREE_ENTRY_BYTES, CellTreeEntry, NO_PARENT};
use wayfarer_package::cell_directory::{
    CELL_ENTRY_BYTES, CELL_FLAG_SUBTREE, CELL_HASH_BYTES, CELL_LEVEL_NODES, CellEntry, NO_TREE_NODE,
};
use wayfarer_package::edges::BLOCK_EDGES;
use wayfarer_package::format::{
    HEADER_V3_LAYOUT_FLAGS, LAYOUT_NODES_BY_RANK, LAYOUT_PACKED_EDGES, LEG_ATTRS_REVISION,
    NO_SLOT_COLUMN, NO_SOURCE_NODE_HIGH, NODE_OWNER_SECTION_ID, PARAM_MUST_UNDERSTAND,
    PORTAL_EDGE_BYTES, PORTAL_ENTERING, PORTAL_REF_BYTES, PORTAL_REF_NO_NODE, PROFILE_SLOT_BYTES,
    PackageFile, PackageFormat, PackageParams, PackageValidation, PortalEdge, PortalRef,
    ProfileSlot, REGION_HAS_NODE_OWNER, REGION_INFO_BYTES, REGION_NEIGHBOUR_BYTES, RegionInfo,
    RegionNeighbour, RoutingPackageError, SECTION_IDENTITY, SECTION_REQUIRED, Section,
    ValidationMode, cut_rule, param_key, profile_code, turn_floor_param,
};
use wayfarer_package::raw::{RawPackage, RawSection, resign};
use wayfarer_package::region;
use wayfarer_package::turn_cost::TURN_FLOOR_REVISION;

/// Monaco compiled in both formats, once.
fn monaco() -> &'static (Vec<u8>, Vec<u8>) {
    static PACKAGES: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    PACKAGES.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let mut packages = [PackageFormat::V2, PackageFormat::V3].map(|format| {
            let output = dir.path().join(format!("monaco-{}.mrt", format.version()));
            let mut request = CompileRequest::new(&pbf, &output).country("MC");
            request.package_format = format;
            let result = compile(&request, &CancelToken::new(), |_| {}).unwrap();
            assert_eq!(result.format_version, format.version());
            std::fs::read(&output).unwrap()
        });
        let v3 = std::mem::take(&mut packages[1]);
        (std::mem::take(&mut packages[0]), v3)
    })
}

/// Monaco in format 3 with every optional attribute group, once.
fn monaco_with_attributes() -> &'static [u8] {
    static PACKAGE: OnceLock<Vec<u8>> = OnceLock::new();
    PACKAGE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let output = dir.path().join("monaco-attributes.mrt");
        let request = CompileRequest::new(&pbf, &output)
            .country("MC")
            .attribute_groups(AttributeGroups::ALL);
        compile(&request, &CancelToken::new(), |_| {}).unwrap();
        std::fs::read(&output).unwrap()
    })
}

fn format_3() -> RawPackage {
    RawPackage::parse(&monaco().1).unwrap()
}

fn open(bytes: &[u8]) -> Result<PackageFile, RoutingPackageError> {
    PackageFile::from_bytes(bytes)
}

fn open_error(raw: &RawPackage) -> String {
    match open(&raw.encode()) {
        Ok(_) => panic!("the package opened"),
        Err(error) => error.to_string(),
    }
}

fn points() -> Vec<GeoPoint> {
    [
        (43.7397, 7.4275),
        (43.7290, 7.4160),
        (43.7316, 7.4199),
        (43.7350, 7.4210),
        (43.7480, 7.4380),
        (43.7250, 7.4130),
    ]
    .into_iter()
    .map(|(lat, lng)| GeoPoint::new(lat, lng))
    .collect()
}

/// `text` with the numbers after `_ns: ` and `_ms: ` (timings) zeroed.
fn without_timings(text: String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(at) = ["_ns: ", "_ms: "]
        .iter()
        .filter_map(|marker| rest.find(marker).map(|at| at + marker.len()))
        .min()
    {
        out.push_str(&rest[..at]);
        rest = rest[at..].trim_start_matches(|c: char| c.is_ascii_digit());
        out.push('0');
    }
    out.push_str(rest);
    out
}

/// Format 3 numbers nodes by CCH rank, so its nodes, edges and shared infos
/// are format 2's in another order: each format-3 element's format-2
/// counterpart, found by position (nodes) and by ends, length and way
/// (edges).
struct Correspondence {
    node: Vec<u32>,
    edge: Vec<u32>,
    shared: Vec<u32>,
}

impl Correspondence {
    fn of(v2: &PackageFile, v3: &PackageFile) -> Self {
        let (a, b) = (v2.view(), v3.view());
        let position = |view: &wayfarer_package::format::Sections<'_>, node: u32| {
            let (lat, lng) = view.node_lat_lng(node);
            (lat.to_bits(), lng.to_bits())
        };
        let by_position: std::collections::HashMap<_, u32> = (0..a.node_count as u32)
            .map(|node| (position(&a, node), node))
            .collect();
        assert_eq!(by_position.len(), a.node_count, "node positions repeat");
        let node = (0..b.node_count as u32)
            .map(|node| by_position[&position(&b, node)])
            .collect::<Vec<_>>();
        let source = |view: &wayfarer_package::format::Sections<'_>| {
            let mut source = vec![0u32; view.edge_count];
            for n in 0..view.node_count {
                for edge in view.first_out[n]..view.first_out[n + 1] {
                    source[edge as usize] = n as u32;
                }
            }
            source
        };
        let (source_a, source_b) = (source(&a), source(&b));
        let key = |view: &wayfarer_package::format::Sections<'_>, source: u32, edge: usize| {
            (
                source,
                view.edge_target(edge),
                view.edge_length[edge].to_bits(),
                view.si_way.get(view.edge_shared_info[edge] as usize),
            )
        };
        // Parallel edges of one way with one length (a way that doubles
        // back) share a key: they are taken in order, as both formats keep
        // a node's edges in one order.
        let mut by_key: std::collections::HashMap<_, std::collections::VecDeque<u32>> =
            std::collections::HashMap::new();
        for (edge, source) in source_a.iter().enumerate() {
            by_key
                .entry(key(&a, *source, edge))
                .or_default()
                .push_back(edge as u32);
        }
        let edge = (0..b.edge_count)
            .map(|edge| {
                let (from, to, length, way) = key(&b, source_b[edge], edge);
                by_key
                    .get_mut(&(node[from as usize], node[to as usize], length, way))
                    .and_then(|edges| edges.pop_front())
                    .unwrap_or_else(|| panic!("edge {edge} has no format-2 counterpart"))
            })
            .collect::<Vec<_>>();
        assert!(
            by_key.values().all(|edges| edges.is_empty()),
            "format 2 has more edges"
        );
        let mut shared = vec![u32::MAX; v3.counts().shared_info_count];
        for (at, edge) in edge.iter().enumerate() {
            let mapped = a.edge_shared_info[*edge as usize];
            let slot = &mut shared[b.edge_shared_info[at] as usize];
            assert!(
                *slot == u32::MAX || *slot == mapped,
                "edge {at}'s shared info"
            );
            *slot = mapped;
        }
        Self { node, edge, shared }
    }

    /// Format 3's edge id of format 2's `edge_id`.
    fn edge_id_in_3(&self, v2: &PackageFile, v3: &PackageFile, edge_id: u64) -> u64 {
        let edge = v2.view().edge_for_id(edge_id).unwrap();
        let at = self.edge.iter().position(|e| *e == edge).unwrap();
        v3.view().edge_id(at)
    }

    /// `value` (a format-3 result as JSON) with its ids made format 2's.
    fn to_format_2(&self, v2: &PackageFile, v3: &PackageFile, value: &mut serde_json::Value) {
        let (a, b) = (v2.view(), v3.view());
        let edge_id = |id: u64| {
            b.edge_for_id(id)
                .map_or(id, |edge| a.edge_id(self.edge[edge as usize] as usize))
        };
        match value {
            serde_json::Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    let map_number = |item: &mut serde_json::Value, f: &dyn Fn(u64) -> u64| {
                        if let Some(id) = item.as_u64() {
                            *item = f(id).into();
                        }
                    };
                    match key.as_str() {
                        "edgeId" | "opposingEdgeId" | "sourceEdgeId" | "targetEdgeId" => {
                            map_number(item, &edge_id)
                        }
                        "lane_approach_edge_id" => {
                            // Instruction parameters carry package-local IDs as decimal strings.
                            let id = item.as_str().unwrap().parse::<u64>().unwrap();
                            let edge = b.edge_for_id(id).expect("approach edge in format 3");
                            *item = a
                                .edge_id(self.edge[edge as usize] as usize)
                                .to_string()
                                .into();
                        }
                        "edgeIds" => {
                            for id in item.as_array_mut().into_iter().flatten() {
                                map_number(id, &edge_id);
                            }
                        }
                        "sharedEdgeInfoId" => {
                            map_number(item, &|id| u64::from(self.shared[(id - 1) as usize]) + 1)
                        }
                        "sourceNodeId" | "targetNodeId" => map_number(item, &|id| {
                            let (ra, rb) = (v2.request_view().unwrap(), v3.request_view().unwrap());
                            let node = (id as i64 - rb.node_id(0)) as usize;
                            ra.node_id(self.node[node]) as u64
                        }),
                        _ => self.to_format_2(v2, v3, item),
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    self.to_format_2(v2, v3, item);
                }
            }
            _ => {}
        }
    }
}

fn monaco_correspondence() -> &'static Correspondence {
    static MAP: OnceLock<Correspondence> = OnceLock::new();
    MAP.get_or_init(|| Correspondence::of(&open(&monaco().0).unwrap(), &open(&monaco().1).unwrap()))
}

/// `value` with the lists whose order follows node or edge ids sorted:
/// joining edges come in their source nodes' order, rejected candidates in
/// edge id order. Guidance reads the angles as a set.
fn sort_id_ordered(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                sort_id_ordered(item);
                let Some(items) = item.as_array_mut() else {
                    continue;
                };
                if key == "junctionJoiningAnglesDeg" {
                    items.sort_by_key(|item| item.as_i64());
                } else if key.ends_with("RejectedCandidates") {
                    items.sort_by_key(|item| item["edgeId"].as_u64());
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(sort_id_ordered),
        _ => {}
    }
}

/// `value` with every key ending in `Ns`, `Ms` or `_ns`/`_ms` (timings)
/// zeroed.
fn zero_timings(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if ["Ns", "Ms", "_ns", "_ms"]
                    .iter()
                    .any(|end| key.ends_with(end))
                    && item.is_number()
                {
                    *item = 0.into();
                } else {
                    zero_timings(item);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(zero_timings),
        _ => {}
    }
}

/// Every route, and a matrix, give the same answer on both formats: the
/// same graph and costs, read through the other table and numbered by rank,
/// so the same paths under format 3's ids.
#[test]
fn a_format_3_package_routes_as_format_2_does() {
    let (v2, v3) = monaco();
    let files = [open(v2).unwrap(), open(v3).unwrap()];
    let map = monaco_correspondence();
    let engines = [v2, v3].map(|bytes| {
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()))
    });
    let points = points();
    // Blocked edges are named by id: the engine maps them to edges through
    // the stored ids (format 2) or the implied ones (format 3).
    let base = files[0].view().edge_id_base;
    let blocked: std::collections::BTreeSet<u64> =
        (0..4_000).step_by(7).map(|slot| base + slot).collect();
    let blocked_3: std::collections::BTreeSet<u64> = blocked
        .iter()
        .map(|id| map.edge_id_in_3(&files[0], &files[1], *id))
        .collect();
    let as_json = |result: &dyn erased::Json, format_3: bool| {
        let mut value = result.json();
        zero_timings(&mut value);
        if format_3 {
            map.to_format_2(&files[0], &files[1], &mut value);
        }
        sort_id_ordered(&mut value);
        value
    };
    // Every profile: format 3 numbers their slots differently.
    for profile in ALL_PROFILES {
        for from in &points {
            for to in &points {
                // A route from a point to itself ties between an edge and
                // its twin, and ties go to the lower edge id.
                if from == to {
                    continue;
                }
                for block in [false, true] {
                    let [a, b] = [0, 1].map(|at| {
                        let mut request = RouteRequest::new(*from, *to, profile);
                        if block {
                            request.options.blocked_edge_ids =
                                std::collections::BTreeSet::clone(if at == 0 {
                                    &blocked
                                } else {
                                    &blocked_3
                                });
                        }
                        let route = engines[at].route(request);
                        match route {
                            Ok(route) => as_json(&route, at == 1),
                            Err(failure) => {
                                let mut value = as_json(&*failure.diagnostics, at == 1);
                                value["error"] = format!("{:?}", failure.error).into();
                                value["segmentIndex"] = failure.segment_index.into();
                                value
                            }
                        }
                    });
                    assert_same(
                        &a,
                        &b,
                        &format!("{profile:?} {from:?} -> {to:?} blocked {block}"),
                    );
                }
            }
        }
    }
    let matrix = |at: usize| {
        let request: RouteMatrixRequest = serde_json::from_value(serde_json::json!({
            "sources": points.iter().map(|p| serde_json::json!({"lat": p.lat, "lng": p.lng})).collect::<Vec<_>>(),
            "targets": points.iter().map(|p| serde_json::json!({"lat": p.lat, "lng": p.lng})).collect::<Vec<_>>(),
            "profile": "wheeled",
        }))
        .unwrap();
        as_json(&engines[at].matrix(request), at == 1)
    };
    // The diagonal ties as a route from a point to itself does.
    let off_diagonal = |mut value: serde_json::Value| {
        let cells = value["cells"].as_array_mut().unwrap();
        for at in 0..points.len() {
            cells[at * points.len() + at]["edgeIds"] = serde_json::Value::Null;
        }
        value
    };
    assert_same(
        &off_diagonal(matrix(0)),
        &off_diagonal(matrix(1)),
        "the matrix",
    );
}

/// Panics naming the first few paths where `a` and `b` differ.
fn assert_same(a: &serde_json::Value, b: &serde_json::Value, what: &str) {
    fn walk(a: &serde_json::Value, b: &serde_json::Value, path: String, out: &mut Vec<String>) {
        use serde_json::Value::{Array, Object};
        if out.len() >= 8 || a == b {
            return;
        }
        match (a, b) {
            (Object(x), Object(y)) if x.len() == y.len() => {
                for (key, item) in x {
                    match y.get(key) {
                        Some(other) => walk(item, other, format!("{path}.{key}"), out),
                        None => out.push(format!("{path}.{key}: missing")),
                    }
                }
            }
            (Array(x), Array(y)) if x.len() == y.len() => {
                for (at, (item, other)) in x.iter().zip(y).enumerate() {
                    walk(item, other, format!("{path}[{at}]"), out);
                }
            }
            _ => out.push(format!("{path}: {a} vs {b}")),
        }
    }
    let mut out = Vec::new();
    walk(a, b, String::new(), &mut out);
    assert!(out.is_empty(), "{what}:\n{}", out.join("\n"));
}

/// Results as JSON, whatever their type.
mod erased {
    pub trait Json {
        fn json(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Json for T {
        fn json(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap()
        }
    }
}

#[test]
fn format_3_drops_stored_ids_and_reserved_sections_and_states_its_params() {
    let (v2, v3) = monaco();
    let (v2, v3) = (open(v2).unwrap(), open(v3).unwrap());
    assert_eq!((v2.format_version(), v3.format_version()), (2, 3));
    assert_eq!(v2.counts(), v3.counts());
    // Smaller but for the request grid (a lattice block is 16 KiB of starts,
    // more than Monaco's whole dense grid) and the stored potentials, which
    // format 2 has no room for.
    let grid_bytes = |file: &PackageFile| {
        file.section_sizes()
            .into_iter()
            .filter(|(name, _)| {
                [
                    "RequestGrid",
                    "GridCellStart",
                    "GridBlocks",
                    "GridBlockCellStart",
                    "CchFirstUp",
                    "CchUpHead",
                    "CchMetric",
                    "CchSearchArcs",
                ]
                .contains(name)
            })
            .map(|(_, len)| len)
            .sum::<usize>()
    };
    assert!(v3.byte_len() - grid_bytes(&v3) < v2.byte_len() - grid_bytes(&v2));
    let names = v3
        .section_sizes()
        .into_iter()
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    for retired in [
        "EdgeId",
        "NodeIdDelta",
        "NodeIdWide",
        "RequestMeta",
        "Reserved1",
        "Reserved12",
    ] {
        assert!(!names.contains(&retired), "{retired}");
    }
    assert!(names.contains(&"PackageParams"));
    // Positions are derived from the fixed-point vectors here.
    assert!(!names.contains(&"NodeLatE7"));
    // Ids are implied by position: edges from the base, nodes in rank
    // order, shared infos from 1. Format 2 stores its own.
    let (a, b) = (v2.view(), v3.view());
    let map = monaco_correspondence();
    assert_eq!(a.edge_id_base, b.edge_id_base);
    for edge in 0..b.edge_count {
        assert_eq!(b.edge_id(edge), b.edge_id_base + edge as u64);
        assert_eq!(b.edge_for_id(b.edge_id(edge)), Some(edge as u32));
        let twin = map.edge[edge] as usize;
        assert_eq!(a.edge_for_id(a.edge_id(twin)), Some(twin as u32));
    }
    assert_eq!(b.edge_for_id(b.edge_id_base + b.edge_count as u64), None);
    // A node's edges keep their order (by way, direction, target position,
    // segment and length), and shared infos are numbered by first edge.
    for node in 0..b.node_count {
        let twin = map.node[node] as usize;
        assert_eq!(
            (b.first_out[node]..b.first_out[node + 1])
                .map(|edge| map.edge[edge as usize])
                .collect::<Vec<_>>(),
            (a.first_out[twin]..a.first_out[twin + 1]).collect::<Vec<_>>(),
            "node {node}"
        );
    }
    let mut next_shared = 0;
    for edge in 0..b.edge_count {
        let shared = b.edge_shared_info[edge];
        assert!(shared <= next_shared, "edge {edge}");
        next_shared = next_shared.max(shared + 1);
    }
    let (ra, rb) = (v2.request_view().unwrap(), v3.request_view().unwrap());
    let mut components = std::collections::HashMap::new();
    let mut back = std::collections::HashMap::new();
    for node in 0..b.node_count as u32 {
        assert_eq!(rb.node_id(node), rb.node_id(0) + i64::from(node));
        let (in_2, in_3) = (
            ra.component_id(map.node[node as usize]),
            rb.component_id(node),
        );
        assert_eq!(*components.entry(in_3).or_insert(in_2), in_2, "node {node}");
        assert_eq!(*back.entry(in_2).or_insert(in_3), in_3, "node {node}");
        assert_eq!(
            ra.component_size(map.node[node as usize]),
            rb.component_size(node)
        );
    }
    let mut seen = vec![false; v2.counts().shared_info_count];
    for shared in 0..v3.counts().shared_info_count {
        assert_eq!(rb.shared_info_id(shared), shared as u64 + 1);
        assert!(!std::mem::replace(
            &mut seen[map.shared[shared] as usize],
            true
        ));
    }
    let (pa, pb) = (v2.params(), v3.params());
    // Components are numbered in node order, so the default one is the
    // same component under another id.
    assert_eq!(
        back[&Some(pa.default_component)],
        Some(pb.default_component)
    );
    // Format 2 has no parameter to name a time zone.
    assert_eq!(pa.time_zone, None);
    assert_eq!(v3.time_zone_rule(), Some("CET-1CEST,M3.5.0,M10.5.0/3"));
    assert_eq!(
        PackageParams {
            default_component: pa.default_component,
            request_grid_spacing: None,
            time_zone: None,
            ..*pb
        },
        *pa
    );
    assert_eq!(v2.metadata(), v3.metadata());
}

#[test]
fn format_3_has_an_identity_hash_apart_from_its_content_hash() {
    let (v2, v3) = monaco();
    let (v2, v3) = (open(v2).unwrap(), open(v3).unwrap());
    assert_eq!(v2.dataset_hash(), v2.content_hash());
    assert_ne!(v3.dataset_hash(), v3.content_hash());

    // An unknown optional section, in the table or anywhere in the file,
    // keeps the identity; the content hash changes.
    let mut raw = format_3();
    raw.sections.push(RawSection {
        id: 600,
        param: 7,
        flags: 0,
        element_bytes: 4,
        bytes: vec![1; 40],
    });
    let extended = open(&raw.encode()).unwrap();
    assert_eq!(extended.dataset_hash(), v3.dataset_hash());
    assert_ne!(extended.content_hash(), v3.content_hash());
    assert_eq!(extended.unknown_sections().len(), 1);
    assert_eq!(extended.unknown_sections()[0].id, 600);
    assert_eq!(extended.unknown_sections()[0].byte_len, 40);
    raw.table_first = true;
    let moved = open(&raw.encode()).unwrap();
    assert_eq!(moved.dataset_hash(), v3.dataset_hash());

    // An unknown IDENTITY section is hashed by every reader.
    let mut raw = format_3();
    raw.sections.push(RawSection {
        id: 601,
        param: 0,
        flags: SECTION_IDENTITY,
        element_bytes: 1,
        bytes: vec![2; 3],
    });
    assert_ne!(
        open(&raw.encode()).unwrap().dataset_hash(),
        v3.dataset_hash()
    );

    // So does any change to an identity section, and the metadata does not.
    let mut raw = format_3();
    let at = raw.position(Section::EdgeLength.id()).unwrap();
    raw.sections[at].bytes[0] ^= 1;
    assert_ne!(
        open(&raw.encode()).unwrap().dataset_hash(),
        v3.dataset_hash()
    );
    let mut raw = format_3();
    let at = raw.position(Section::Metadata.id()).unwrap();
    raw.sections[at].bytes.extend_from_slice(b"  ");
    assert_eq!(
        open(&raw.encode()).unwrap().dataset_hash(),
        v3.dataset_hash()
    );
}

#[test]
fn verify_hashes_every_section_and_the_table_wherever_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let mut raw = format_3();
    raw.sections.push(RawSection {
        id: 600,
        param: 0,
        flags: 0,
        element_bytes: 1,
        bytes: vec![5; 3],
    });
    for table_first in [false, true] {
        raw.table_first = table_first;
        let path = dir.path().join(format!("routing-{table_first}.mrt"));
        std::fs::write(&path, raw.encode()).unwrap();
        let verified = PackageFile::verify(&path).unwrap();
        let package = PackageFile::open(&path).unwrap();
        assert_eq!(verified.dataset_hash, package.dataset_hash());
        assert_eq!(verified.content_hash, package.content_hash());
        assert_eq!(verified.sections.len(), raw.sections.len());
        assert!(
            verified
                .sections
                .iter()
                .any(|section| section.name == "unknown" && section.id == 600)
        );
        // A flipped byte in a section, or in the padding, is caught. It goes
        // to another file: Windows refuses to rewrite one `package` maps.
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let flipped = dir.path().join(format!("flipped-{table_first}.mrt"));
        std::fs::write(&flipped, &bytes).unwrap();
        assert!(PackageFile::verify(&flipped).is_err());
    }
}

#[test]
fn the_table_must_be_sorted_without_repeats() {
    let mut raw = format_3();
    raw.sections.swap(1, 2);
    assert!(
        open_error(&raw).contains("not sorted"),
        "{}",
        open_error(&raw)
    );
    let mut raw = format_3();
    let copy = raw.sections[3].clone();
    raw.sections.insert(3, copy);
    assert!(open_error(&raw).contains("not sorted"));
    // A known section never takes a parameter.
    let mut raw = format_3();
    raw.sections[3].param = 1;
    assert!(open_error(&raw).contains("parameter"));
}

#[test]
fn known_sections_keep_their_element_size_and_flags() {
    let at = |raw: &RawPackage| raw.position(Section::EdgeLength.id()).unwrap();
    let mut raw = format_3();
    let edge_length = at(&raw);
    raw.sections[edge_length].element_bytes = 8;
    assert!(open_error(&raw).contains("element size"));
    // Dropping IDENTITY would let two graphs share an identity hash.
    let mut raw = format_3();
    raw.sections[edge_length].flags = SECTION_REQUIRED;
    assert!(open_error(&raw).contains("flags"));
    let mut raw = format_3();
    raw.sections[edge_length].flags |= 1 << 5;
    assert!(open_error(&raw).contains("unknown flags"));
}

#[test]
fn an_unknown_required_section_needs_a_newer_build() {
    let mut raw = format_3();
    raw.sections.push(RawSection {
        id: 517,
        param: 0,
        flags: SECTION_REQUIRED,
        element_bytes: 4,
        bytes: vec![0; 8],
    });
    let error = open(&raw.encode()).unwrap_err();
    assert!(matches!(error, RoutingPackageError::TooNew(_)), "{error}");
    assert!(error.to_string().contains("section 517"), "{error}");
    // Experimental sections are never REQUIRED.
    let mut raw = format_3();
    raw.sections.push(RawSection {
        id: 0x8000_0001,
        param: 0,
        flags: SECTION_REQUIRED,
        element_bytes: 1,
        bytes: Vec::new(),
    });
    assert!(open_error(&raw).contains("experimental"));
}

#[test]
fn mandatory_sections_are_present_and_retired_ones_absent() {
    let mut raw = format_3();
    let at = raw.position(Section::EdgeHeadingStart.id()).unwrap();
    raw.sections.remove(at);
    assert!(open_error(&raw).contains("missing"), "{}", open_error(&raw));
    // A retired id is never read again, nor reused.
    let mut raw = format_3();
    let at = raw.position(Section::EdgeLength.id()).unwrap();
    raw.sections.insert(
        at,
        RawSection {
            id: Section::EdgeId.id(),
            param: 0,
            flags: SECTION_REQUIRED | SECTION_IDENTITY,
            element_bytes: 4,
            bytes: Vec::new(),
        },
    );
    assert!(open_error(&raw).contains("retired"));
    // A conditional section present against its rule.
    let mut raw = format_3();
    let at = raw
        .position(Section::NodeLngE7.id())
        .unwrap_or_else(|| raw.position(Section::NodeLatLng.id()).unwrap());
    raw.sections.insert(
        at,
        RawSection {
            id: Section::NodeLatE7.id(),
            param: 0,
            flags: SECTION_REQUIRED | SECTION_IDENTITY,
            element_bytes: 4,
            bytes: Vec::new(),
        },
    );
    assert!(open_error(&raw).contains("against its rule"));
}

#[test]
fn sections_may_not_overlap_or_leave_gaps() {
    let raw = format_3();
    let bytes = raw.encode();
    let table_offset = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
    let entry_offset = |index: usize| table_offset + index * 64 + 16;
    // The second section moved onto the first.
    let mut overlapping = bytes.clone();
    let first = overlapping[entry_offset(0)..entry_offset(0) + 8].to_vec();
    overlapping[entry_offset(1)..entry_offset(1) + 8].copy_from_slice(&first);
    resign(&mut overlapping);
    // A section moved 64 bytes on, into the next one or the table.
    let mut gap = bytes.clone();
    let at = entry_offset(raw.sections.len() / 2);
    let moved = u64::from_le_bytes(gap[at..at + 8].try_into().unwrap()) + 64;
    gap[at..at + 8].copy_from_slice(&moved.to_le_bytes());
    resign(&mut gap);
    // Trailing bytes after the table.
    let mut longer = bytes.clone();
    longer.extend_from_slice(&[0; 64]);
    // A misaligned table.
    let mut misaligned = bytes.clone();
    misaligned[16..24].copy_from_slice(&(table_offset as u64 + 8).to_le_bytes());
    resign(&mut misaligned);
    for (case, bytes) in [
        ("overlap", overlapping),
        ("gap", gap),
        ("trailing bytes", longer),
        ("misaligned table", misaligned),
    ] {
        let error = open(&bytes).unwrap_err();
        assert!(
            matches!(error, RoutingPackageError::Invalid(_)),
            "{case}: {error}"
        );
    }
}

#[test]
fn unknown_layout_flags_and_header_bytes_are_refused() {
    let mut raw = format_3();
    raw.header[HEADER_V3_LAYOUT_FLAGS + 1] |= 1;
    let error = open(&raw.encode()).unwrap_err();
    assert!(matches!(error, RoutingPackageError::TooNew(_)), "{error}");
    let mut raw = format_3();
    raw.header[200] = 1;
    assert!(open_error(&raw).contains("reserved header bytes"));
    // Too many entries for any package.
    let mut bytes = monaco().1.clone();
    bytes[12..16].copy_from_slice(&5000u32.to_le_bytes());
    resign(&mut bytes);
    assert!(open(&bytes).unwrap_err().to_string().contains("entries"));
}

/// [`Section::PackageParams`] with `edit` applied to its (key, flags,
/// value) entries.
fn with_params(edit: impl FnOnce(&mut Vec<(u32, u32, u64)>)) -> RawPackage {
    let mut raw = format_3();
    let at = raw.position(Section::PackageParams.id()).unwrap();
    let mut entries = raw.sections[at]
        .bytes
        .as_chunks::<16>()
        .0
        .iter()
        .map(|entry| {
            (
                u32::from_le_bytes(entry[0..4].try_into().unwrap()),
                u32::from_le_bytes(entry[4..8].try_into().unwrap()),
                u64::from_le_bytes(entry[8..16].try_into().unwrap()),
            )
        })
        .collect::<Vec<_>>();
    edit(&mut entries);
    raw.sections[at].bytes = entries
        .into_iter()
        .flat_map(|(key, flags, value)| {
            let mut entry = key.to_le_bytes().to_vec();
            entry.extend_from_slice(&flags.to_le_bytes());
            entry.extend_from_slice(&value.to_le_bytes());
            entry
        })
        .collect();
    raw
}

#[allow(deprecated)]
#[test]
fn package_params_are_checked_and_drafts_are_refused() {
    // Released format 3 writes no draft revision.
    assert!(
        !with_params(|_| {}).sections.iter().any(|section| section.id
            == Section::PackageParams.id()
            && section.bytes.as_chunks::<16>().0.iter().any(|entry| {
                u32::from_le_bytes(entry[0..4].try_into().unwrap()) == param_key::DRAFT_REVISION
            }))
    );
    // A development build's draft, of any revision, is refused as outdated.
    for revision in [1, 6, 7] {
        let draft = with_params(|entries| {
            let at = entries.partition_point(|entry| entry.0 < param_key::DRAFT_REVISION);
            entries.insert(
                at,
                (param_key::DRAFT_REVISION, PARAM_MUST_UNDERSTAND, revision),
            );
        });
        let error = open(&draft.encode()).unwrap_err();
        assert!(
            matches!(error, RoutingPackageError::Outdated(_))
                && error.to_string().contains("draft"),
            "{error}"
        );
    }

    // An unknown key is skipped unless it must be understood.
    let skipped = with_params(|entries| entries.push((40, 0, 9)));
    assert!(open(&skipped.encode()).is_ok());
    let needed = with_params(|entries| entries.push((40, PARAM_MUST_UNDERSTAND, 9)));
    let error = open(&needed.encode()).unwrap_err();
    assert!(matches!(error, RoutingPackageError::TooNew(_)), "{error}");

    // Monaco's time zone (from its country) names a POSIX TZ rule in the
    // string table; string 0 is a road name.
    assert_eq!(
        open(&format_3().encode()).unwrap().time_zone_rule(),
        Some("CET-1CEST,M3.5.0,M10.5.0/3")
    );
    let set_zone = |flags: u32, id: u64| {
        with_params(|entries| {
            for entry in entries.iter_mut() {
                if entry.0 == param_key::TIME_ZONE {
                    *entry = (param_key::TIME_ZONE, flags, id);
                }
            }
        })
    };
    for id in [0, u64::from(u32::MAX)] {
        let error = open_error(&set_zone(PARAM_MUST_UNDERSTAND, id));
        assert!(error.contains("time zone"), "{id}: {error}");
    }
    assert!(open_error(&set_zone(0, 0)).contains("flags"));
    let without_zone =
        with_params(|entries| entries.retain(|entry| entry.0 != param_key::TIME_ZONE));
    assert_eq!(open(&without_zone.encode()).unwrap().time_zone(), None);

    let missing = with_params(|entries| entries.retain(|entry| entry.0 != param_key::REACH_CAP));
    assert!(open_error(&missing).contains("missing"));
    let unsorted = with_params(|entries| entries.swap(0, 1));
    assert!(open_error(&unsorted).contains("sorted"));
    let wrong_flags = with_params(|entries| entries[0].1 = 0);
    assert!(open_error(&wrong_flags).contains("flags"));
    // Values are checked as the JSON's were.
    let bad_sar = with_params(|entries| {
        for entry in entries.iter_mut() {
            if entry.0 == param_key::SAR_WRONG_WAY_MIN_FACTOR {
                entry.2 = 0.5f64.to_bits();
            }
        }
    });
    assert!(open_error(&bad_sar).contains("sar"));
    // The costing model comes from the parameters, not the JSON.
    let newer_model = with_params(|entries| {
        for entry in entries.iter_mut() {
            if entry.0 == param_key::COSTING_MODEL_VERSION {
                entry.2 = 9_999;
            }
        }
    });
    assert_eq!(
        open(&newer_model.encode())
            .unwrap()
            .metadata()
            .costing_model_version,
        9_999
    );
    assert!(RoutingPackage::from_bytes(&newer_model.encode()).is_err());
}

#[allow(deprecated)]
const ALL_PROFILES: [MobilityProfile; 6] = [
    MobilityProfile::Default,
    MobilityProfile::Wheeled,
    MobilityProfile::Tracked,
    MobilityProfile::Emergency,
    MobilityProfile::OnFoot,
    MobilityProfile::Legged,
];

/// Every mask of both packages admits the same profiles, through each
/// package's own bits: format 3 numbers five slots (`Default` shares
/// `Wheeled`'s) where format 2 has six fixed ones.
#[test]
fn format_3_numbers_its_profile_slots_and_widens_the_masks() {
    let (v2, v3) = monaco();
    let (v2, v3) = (open(v2).unwrap(), open(v3).unwrap());
    assert_eq!(v2.profiles().slot_count(), 6);
    assert_eq!(v3.profiles().slot_count(), 5);
    assert_eq!(
        ALL_PROFILES.map(|profile| v3.profile_bit(profile)),
        [1, 1, 2, 4, 8, 16]
    );
    assert_eq!(
        ALL_PROFILES.map(|profile| v2.profile_bit(profile)),
        [1, 2, 4, 8, 16, 32]
    );
    for profile in ALL_PROFILES {
        assert_eq!(
            v2.column_for(profile),
            v3.column_for(profile),
            "{profile:?}"
        );
        assert_eq!(
            v2.heuristic_cost_per_m(profile).to_bits(),
            v3.heuristic_cost_per_m(profile).to_bits(),
            "{profile:?}"
        );
    }
    let names = v3
        .section_sizes()
        .into_iter()
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    for wide in [
        "ProfileSlots",
        "EdgeClassFields",
        "SimpleMask16",
        "ComplexMask16",
        "BarrierAccess32",
        "NodeReachSaturated16",
    ] {
        assert!(names.contains(&wide), "{wide}");
    }
    for narrow in [
        "EdgeProfileAccess",
        "SimpleMask",
        "ComplexMask",
        "BarrierAccess",
        "NodeReachSaturated",
    ] {
        assert!(!names.contains(&narrow), "{narrow}");
    }
    // The header no longer holds profile columns or heuristic costs.
    let header = &monaco().1[..256];
    assert!(header[88..224].iter().all(|byte| *byte == 0));
    // Format 3 numbers nodes and edges by rank: each element is compared
    // with its format-2 counterpart, and restriction rows as multisets.
    let (a, b) = (v2.view(), v3.view());
    let map = monaco_correspondence();
    let profiles = |package: &PackageFile, mask: u16| {
        ALL_PROFILES.map(|profile| mask & package.profile_bit(profile) != 0)
    };
    for edge in 0..b.edge_count {
        let twin = map.edge[edge] as usize;
        assert_eq!(
            profiles(&v2, a.edge_access(twin).profiles()),
            profiles(&v3, b.edge_access(edge).profiles()),
            "edge {edge}"
        );
        assert_eq!(
            a.edge_access(twin).sar(),
            b.edge_access(edge).sar(),
            "edge {edge}"
        );
    }
    let simple =
        |package: &PackageFile, view: &wayfarer_package::format::Sections<'_>, mapped: bool| {
            let edge = |e: u32| if mapped { map.edge[e as usize] } else { e };
            let mut rows = (0..view.simple_from.len())
                .map(|row| {
                    (
                        edge(view.simple_from[row]),
                        edge(view.simple_to[row]),
                        profiles(package, view.simple_mask.get(row)),
                    )
                })
                .collect::<Vec<_>>();
            rows.sort();
            rows
        };
    assert_eq!(simple(&v2, &a, false), simple(&v3, &b, true));
    let complex =
        |package: &PackageFile, view: &wayfarer_package::format::Sections<'_>, mapped: bool| {
            let edge = |e: u32| if mapped { map.edge[e as usize] } else { e };
            let mut rows = (0..view.complex_to.len())
                .map(|row| {
                    let prefix = &view.complex_prefix_pool[view.complex_prefix_start[row] as usize
                        ..view.complex_prefix_start[row + 1] as usize];
                    (
                        prefix.iter().map(|e| edge(*e)).collect::<Vec<_>>(),
                        edge(view.complex_to[row]),
                        profiles(package, view.complex_mask.get(row)),
                    )
                })
                .collect::<Vec<_>>();
            rows.sort();
            rows
        };
    assert_eq!(complex(&v2, &a, false), complex(&v3, &b, true));
    let saturated = [&v2, &v3].map(|package| {
        package.profile_masks(Section::NodeReachSaturated, Section::NodeReachSaturated16)
    });
    for node in 0..b.node_count {
        let twin = map.node[node] as usize;
        assert_eq!(
            profiles(&v2, saturated[0].get(twin)),
            profiles(&v3, saturated[1].get(node)),
            "node {node}"
        );
    }
    assert_eq!(a.barrier_node.len(), b.barrier_node.len());
    let barriers =
        |package: &PackageFile, view: &wayfarer_package::format::Sections<'_>, mapped: bool| {
            let mut rows = (0..view.barrier_node.len())
                .map(|at| {
                    let node = view.barrier_node[at];
                    (
                        if mapped {
                            map.node[node as usize]
                        } else {
                            node
                        },
                        view.barrier_class[at],
                        ALL_PROFILES.map(|profile| {
                            format!(
                                "{:?}",
                                view.barrier_access
                                    .get(at)
                                    .effect(package.profile_bit(profile))
                            )
                        }),
                    )
                })
                .collect::<Vec<_>>();
            rows.sort();
            rows
        };
    assert_eq!(barriers(&v2, &a, false), barriers(&v3, &b, true));
}

/// The format-3 package with its slots replaced by `edit`'s.
fn with_slots(edit: impl FnOnce(&mut Vec<ProfileSlot>)) -> RawPackage {
    let mut raw = format_3();
    let at = raw.position(Section::ProfileSlots.id()).unwrap();
    let mut slots = raw.sections[at]
        .bytes
        .as_chunks::<PROFILE_SLOT_BYTES>()
        .0
        .iter()
        .map(|bytes| ProfileSlot::from_bytes(bytes).unwrap())
        .collect::<Vec<_>>();
    edit(&mut slots);
    raw.sections[at].bytes = slots.into_iter().flat_map(ProfileSlot::to_bytes).collect();
    raw
}

#[test]
fn profile_slots_are_checked() {
    // Flags and reserved bytes are zero.
    for byte in [2, 3, 16, 31] {
        let mut raw = format_3();
        let at = raw.position(Section::ProfileSlots.id()).unwrap();
        raw.sections[at].bytes[byte] = 1;
        assert!(open_error(&raw).contains("profile slots"), "byte {byte}");
    }
    type Edit = fn(&mut Vec<ProfileSlot>);
    let cases: [(&str, Edit); 6] = [
        ("profile slot codes", |slots| slots[1].code = slots[0].code),
        ("profile slot codes", |slots| slots[2].code = 0),
        ("too many profile slots", |slots| {
            for code in 0..10 {
                slots.push(ProfileSlot {
                    code: profile_code::PRIVATE + code,
                    column: NO_SLOT_COLUMN,
                    heuristic_cost_per_m: 0.0,
                });
            }
        }),
        ("profile column out of range", |slots| slots[0].column = 7),
        ("heuristic", |slots| slots[3].heuristic_cost_per_m = -1.0),
        ("heuristic", |slots| {
            slots[3].heuristic_cost_per_m = f64::NAN
        }),
    ];
    for (expected, edit) in cases {
        let error = open_error(&with_slots(edit));
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

/// A 1.x compiler may add a slot this build doesn't know (a bicycle, say):
/// the package still opens, its bit matches no profile, and every route is
/// the same.
#[test]
fn a_slot_of_an_unknown_profile_is_kept_and_matches_no_profile() {
    let mut raw = with_slots(|slots| {
        slots.push(ProfileSlot {
            code: profile_code::BICYCLE,
            column: NO_SLOT_COLUMN,
            heuristic_cost_per_m: 0.25,
        })
    });
    // Bicycles may use every edge.
    let at = raw.position(Section::EdgeClassFields.id()).unwrap();
    for fields in raw.sections[at].bytes.as_chunks_mut::<8>().0 {
        fields[0] |= 1 << 5;
    }
    let bytes = raw.encode();
    let package = open(&bytes).unwrap();
    assert_eq!(package.profiles().slot_count(), 6);
    assert_eq!(package.profile_bit(MobilityProfile::Wheeled), 1);
    assert_eq!(package.profile_bit(MobilityProfile::Legged), 16);
    let engines = [&monaco().1, &bytes].map(|bytes| {
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()))
    });
    let points = points();
    for profile in [MobilityProfile::Tracked, MobilityProfile::Legged] {
        for to in &points[1..] {
            let [a, b] = engines.each_ref().map(|engine| {
                without_timings(format!(
                    "{:?}",
                    engine.route(RouteRequest::new(points[0], *to, profile))
                ))
            });
            assert_eq!(a, b, "{profile:?} -> {to:?}");
        }
    }
}

/// A request for a profile the package has no slot for is refused with a
/// typed error.
#[test]
fn a_profile_without_a_slot_is_refused() {
    let raw = with_slots(|slots| {
        let tracked = slots
            .iter_mut()
            .find(|slot| slot.code == profile_code::TRACKED)
            .unwrap();
        tracked.code = profile_code::PRIVATE;
    });
    let bytes = raw.encode();
    assert_eq!(
        open(&bytes).unwrap().profile_bit(MobilityProfile::Tracked),
        0
    );
    let engine = RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(&bytes).unwrap()));
    let points = points();
    let route = |profile| engine.route(RouteRequest::new(points[0], points[1], profile));
    let refused = format!("{:?}", route(MobilityProfile::Tracked).unwrap_err().error);
    assert!(refused.contains("ImpossibleMobilityProfile"), "{refused}");
    assert!(route(MobilityProfile::Wheeled).is_ok());
}

/// The bicycle and truck groups give a package those profiles' slots: both
/// route there, at their own speeds, and a truck's dimensions keep it off
/// roads whose limits it exceeds. A package without the groups refuses them
/// and says why.
#[test]
fn the_bicycle_and_truck_groups_give_their_profiles_a_slot() {
    let bytes = monaco_with_attributes();
    let file = open(bytes).unwrap();
    for profile in [MobilityProfile::Bicycle, MobilityProfile::Truck] {
        assert_ne!(file.profile_bit(profile), 0, "{profile:?}");
        assert_eq!(open(&monaco().1).unwrap().profile_bit(profile), 0);
    }
    let engine = RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()));
    let points = points();
    let route = |request: RouteRequest| engine.route(request);
    let duration = |profile| {
        route(RouteRequest::new(points[0], points[1], profile))
            .unwrap_or_else(|failure| panic!("{profile:?}: {:?}", failure.error))
            .duration_s
    };
    let (wheeled, on_foot, bicycle, truck) = (
        duration(MobilityProfile::Wheeled),
        duration(MobilityProfile::OnFoot),
        duration(MobilityProfile::Bicycle),
        duration(MobilityProfile::Truck),
    );
    assert!(
        wheeled < bicycle && bicycle < on_foot,
        "{wheeled} {bicycle} {on_foot}"
    );
    assert!(truck >= wheeled, "{truck} {wheeled}");

    // A road train of the largest dimensions: no road it uses may set a
    // limit below them, so its route costs at least the default truck's.
    let mut request = RouteRequest::new(points[0], points[1], MobilityProfile::Truck);
    let normal = route(request.clone()).unwrap().cost;
    let truck = &mut request.options.costing.truck;
    (truck.length_m, truck.weight_t, truck.height_m) = (60.0, 400.0, 10.0);
    if let Ok(result) = route(request) {
        assert!(result.cost >= normal, "{} {normal}", result.cost);
    }

    let plain =
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(&monaco().1).unwrap()));
    for (profile, group) in [
        (MobilityProfile::Bicycle, "--attributes bicycle"),
        (MobilityProfile::Truck, "--attributes truck"),
    ] {
        let refused = plain
            .route(RouteRequest::new(points[0], points[1], profile))
            .unwrap_err()
            .error;
        assert!(refused.to_string().contains(group), "{refused}");
    }
}

/// Barrier access names only bits of the package's slots.
#[test]
fn barrier_access_is_checked_against_the_slot_count() {
    let mut raw = format_3();
    let at = raw.position(Section::BarrierAccess32.id()).unwrap();
    assert!(
        !raw.sections[at].bytes.is_empty(),
        "Monaco has barrier nodes"
    );
    // A gate for a sixth slot.
    raw.sections[at].bytes[2] |= 1 << 5;
    assert!(open_error(&raw).contains("barrier"));
}

/// Every shared info's leg attributes, as legs report them.
fn leg_infos(bytes: &[u8]) -> Vec<wayfarer_package::SharedEdgeInfo> {
    let file = open(bytes).unwrap();
    let view = file.request_view().unwrap();
    let infos: Vec<_> = (0..)
        .map_while(|shared| view.class_parts(shared).map(|_| shared))
        .map(|shared| view.leg_shared_info(shared).unwrap())
        .collect();
    assert!(!infos.is_empty());
    infos
}

/// The attribute-class records carry their revision in the table entry's
/// `param` (design section 5.3), and a newer revision's records, with
/// fields this build doesn't know appended, still read.
#[test]
fn attribute_class_records_carry_their_revision() {
    // Without attribute groups a compile writes revision 1's records.
    let plain = format_3();
    let at = plain.position(Section::AttrClassBytes.id()).unwrap();
    assert_eq!(plain.sections[at].param, 1);
    let raw = RawPackage::parse(monaco_with_attributes()).unwrap();
    let at = raw.position(Section::AttrClassBytes.id()).unwrap();
    assert_eq!(raw.sections[at].param, LEG_ATTRS_REVISION);
    let mut bad = raw.clone();
    bad.sections[at].param = 0;
    assert!(
        open_error(&bad).contains("parameter"),
        "{}",
        open_error(&bad)
    );
    // Two revisions of the records sort apart but are still one section.
    let mut twice = raw.clone();
    let mut copy = twice.sections[at].clone();
    copy.param = LEG_ATTRS_REVISION + 1;
    twice.sections.insert(at + 1, copy);
    assert!(
        open_error(&twice).contains("more than once"),
        "{}",
        open_error(&twice)
    );

    // A newer revision: three more bytes after each record's leg part.
    let before = leg_infos(monaco_with_attributes());
    let starts_at = raw.position(Section::AttrClassStart64.id()).unwrap();
    let starts: Vec<u64> = raw.sections[starts_at]
        .bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect();
    let old_bytes = &raw.sections[at].bytes;
    let (mut new_starts, mut new_bytes) = (vec![0u64], Vec::new());
    for pair in starts.windows(2) {
        new_bytes.extend_from_slice(&old_bytes[pair[0] as usize..pair[1] as usize]);
        new_bytes.extend_from_slice(&[1, 9, 0]);
        new_starts.push(new_bytes.len() as u64);
    }
    let mut newer = raw.clone();
    newer.sections[starts_at].bytes = new_starts.iter().flat_map(|s| s.to_le_bytes()).collect();
    newer.sections[at].bytes = new_bytes;
    newer.sections[at].param = LEG_ATTRS_REVISION + 1;
    assert_eq!(leg_infos(&newer.encode()), before);
    // The same bytes claiming this revision have bytes after their fields.
    newer.sections[at].param = LEG_ATTRS_REVISION;
    let file = open(&newer.encode()).unwrap();
    assert!(file.request_view().unwrap().leg_shared_info(0).is_none());
}

/// With every attribute group, format 3 stores revision 2's attributes
/// (Monaco tags `cycleway:left`, `bicycle=dismount`, `maxlength`, `hazmat`
/// and `indoor`) and lists the groups; without, it stores and lists none,
/// and only the attribute class sections and the parameters differ.
#[test]
fn attribute_groups_are_stored_and_listed_when_chosen() {
    use wayfarer_package::{CycleLane, Hazmat};
    let with = open(monaco_with_attributes()).unwrap();
    assert_eq!(with.params().attribute_groups, AttributeGroups::ALL);
    let infos = leg_infos(monaco_with_attributes());
    assert!(infos.iter().any(|info| {
        info.cycle_lane_forward == CycleLane::Lane || info.cycle_lane_backward == CycleLane::Lane
    }));
    assert!(infos.iter().any(|info| info.bicycle_dismount));
    assert!(infos.iter().any(|info| info.max_length_cm == Some(1000)));
    assert!(infos.iter().any(|info| info.hazmat_denied == Hazmat::ALL));
    assert!(infos.iter().any(|info| info.is_indoor));

    let (v2, v3) = monaco();
    for bytes in [v2, v3] {
        assert!(open(bytes).unwrap().params().attribute_groups.is_empty());
        for info in leg_infos(bytes) {
            let mut cleared = info.clone();
            cleared.keep_attribute_groups(AttributeGroups::NONE);
            assert_eq!(cleared, info);
        }
    }
    let (plain, with) = (
        format_3(),
        RawPackage::parse(monaco_with_attributes()).unwrap(),
    );
    let differing: Vec<_> = with
        .sections
        .iter()
        .filter(|section| {
            plain
                .position(section.id)
                .is_none_or(|at| plain.sections[at].bytes != section.bytes)
        })
        .map(|section| section.id)
        .collect();
    let class_sections = [
        Section::AttrClassBytes,
        Section::AttrClassStart64,
        Section::SharedAttrClass,
        Section::SharedInfoName,
        Section::SharedInfoRef,
        Section::SharedInfoRouteRefStart,
        Section::SharedInfoRouteRefPool,
        Section::StringBytes,
        Section::StringStart64,
        Section::ConditionalPool,
        Section::PackageParams,
        Section::Metadata,
        // Derived: its cell hashes cover the shared-info sections above.
        Section::CellDirectory,
        // The bicycle and truck groups add those profiles' slots, and their
        // bits to every mask.
        Section::ProfileSlots,
        Section::EdgeBlocks,
        Section::EdgeClassFields,
        Section::EdgeClassPace,
        Section::SimpleMask16,
        Section::ComplexMask16,
        Section::BarrierAccess32,
        Section::NodeReachSaturated16,
    ]
    .map(Section::id);
    assert!(
        differing.iter().all(|id| class_sections.contains(id)),
        "{differing:?}"
    );

    // A package listing groups its revision-1 classes can't hold is refused.
    let mut lying = format_3();
    let at = lying.position(Section::PackageParams.id()).unwrap();
    let mut params = PackageParams::from_section(&lying.sections[at].bytes).unwrap();
    params.attribute_groups = AttributeGroups::TRUCK;
    lying.sections[at].bytes = params
        .to_section()
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    assert!(
        open_error(&lying).contains("attribute groups"),
        "{}",
        open_error(&lying)
    );
}

/// Every node states its OSM node id, the reverse lookup finds it, and the
/// region info is a stand-alone package's over the nodes' extent.
#[test]
fn format_3_states_osm_node_ids_and_a_stand_alone_region() {
    let file = open(&monaco().1).unwrap();
    let view = file.view();
    let mut with_id = 0;
    let mut extent = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
    for node in 0..view.node_count as u32 {
        if let Some(id) = view.osm_node_id(node) {
            with_id += 1;
            assert!(id > 0);
            assert!(view.nodes_with_osm_id(id).contains(&node), "node {node}");
        }
        let (lat, lng) = view.node_e7(node);
        extent = [
            extent[0].min(lat),
            extent[1].min(lng),
            extent[2].max(lat),
            extent[3].max(lng),
        ];
    }
    // Monaco's only nodes without one are crossings the compiler inserted.
    assert!(with_id * 100 >= view.node_count * 99, "{with_id}");
    assert_eq!(file.region_info(), Some(&RegionInfo::stand_alone(extent)));
    let v2 = open(&monaco().0).unwrap();
    assert_eq!(v2.region_info(), None);
    assert!(
        v2.view()
            .nodes_with_osm_id(view.osm_node_id(0).unwrap())
            .is_empty()
    );
    for section in [
        Section::RegionInfo,
        Section::NodeSourceIdLow,
        Section::NodeSourceIdHigh,
    ] {
        assert_eq!(
            section.format_3_flags(),
            SECTION_REQUIRED | SECTION_IDENTITY
        );
        assert!(!v2.has_section(section));
    }
}

/// The format-3 package with its region info replaced by `edit`'s.
fn with_region(edit: impl FnOnce(&mut RegionInfo)) -> RawPackage {
    let mut raw = format_3();
    let at = raw.position(Section::RegionInfo.id()).unwrap();
    let mut region = RegionInfo::from_bytes(raw.sections[at].bytes.as_slice().try_into().unwrap());
    edit(&mut region);
    raw.sections[at].bytes = region.to_bytes().to_vec();
    raw
}

#[test]
fn region_info_is_checked() {
    // A bundle member's ids, boundary, halo and an unknown cut rule are kept.
    let raw = with_region(|region| {
        region.region_id = [7; 16];
        region.bundle_id = [9; 16];
        region.boundary_hash = [3; 32];
        region.halo_m = 2_000;
        region.cut_rule = 99;
        region.cut_param = 12;
    });
    let file = open(&raw.encode()).unwrap();
    let region = file.region_info().unwrap();
    assert_eq!((region.region_id, region.cut_rule), ([7; 16], 99));
    // Its identity changes with them.
    assert_ne!(
        file.dataset_hash(),
        open(&monaco().1).unwrap().dataset_hash()
    );
    // A flag this build doesn't know needs a newer build.
    let error = open(&with_region(|region| region.flags = 1 << 4).encode()).unwrap_err();
    assert!(matches!(error, RoutingPackageError::TooNew(_)), "{error}");
    // Stub nodes without the `NodeOwner` section that lists them.
    let error = open_error(&with_region(|region| region.flags = REGION_HAS_NODE_OWNER));
    assert!(error.contains("node owner"), "{error}");
    let mut owner = format_3();
    let node_count = open(&monaco().1).unwrap().counts().node_count;
    owner.sections.push(RawSection {
        id: NODE_OWNER_SECTION_ID,
        param: 0,
        flags: SECTION_IDENTITY,
        element_bytes: 8,
        bytes: vec![0; 8 * node_count.div_ceil(64)],
    });
    owner.sections.sort_by_key(|section| section.id);
    let error = open_error(&owner);
    assert!(error.contains("node owner"), "{error}");
    let at = owner.position(Section::RegionInfo.id()).unwrap();
    owner.sections[at].bytes[92] = REGION_HAS_NODE_OWNER as u8;
    assert!(open(&owner.encode()).is_ok());
    // The extent is a box on the globe.
    type Edit = fn(&mut RegionInfo);
    let cases: [Edit; 3] = [
        |region| region.extent_e7.swap(0, 2),
        |region| region.extent_e7[2] = 900_000_001,
        |region| region.extent_e7[1] = -1_800_000_001,
    ];
    for edit in cases {
        assert!(open_error(&with_region(edit)).contains("region extent"));
    }
    // Exactly one region info.
    let mut raw = format_3();
    let at = raw.position(Section::RegionInfo.id()).unwrap();
    raw.sections[at].bytes.extend([0; REGION_INFO_BYTES]);
    assert!(open_error(&raw).contains("one region info"));
}

#[test]
fn osm_node_ids_are_checked() {
    // A node without an OSM node has a zero low part.
    let mut raw = format_3();
    let high = raw.position(Section::NodeSourceIdHigh.id()).unwrap();
    raw.sections[high].bytes[0..2].copy_from_slice(&NO_SOURCE_NODE_HIGH.to_le_bytes());
    let low = raw.position(Section::NodeSourceIdLow.id()).unwrap();
    raw.sections[low].bytes[0..4].copy_from_slice(&5u32.to_le_bytes());
    assert!(open_error(&raw).contains("node source ids"));
    raw.sections[low].bytes[0..4].fill(0);
    let file = open(&raw.encode()).unwrap();
    assert_eq!(file.view().osm_node_id(0), None);
    // One id per node.
    for section in [Section::NodeSourceIdLow, Section::NodeSourceIdHigh] {
        let mut raw = format_3();
        let at = raw.position(section.id()).unwrap();
        let element = raw.sections[at].element_bytes as usize;
        let len = raw.sections[at].bytes.len();
        raw.sections[at].bytes.truncate(len - element);
        assert!(open_error(&raw).contains("header counts"), "{section:?}");
    }
}

/// Format 3 numbers nodes by CCH rank (`docs/design/format-3.md`, section
/// 8): the layout says so, the ranks are implied, and the cell tree states
/// each dissection cell's range of ranks.
#[test]
fn format_3_numbers_nodes_by_rank_and_states_the_cell_tree() {
    let (v2, v3) = monaco();
    let (v2, v3) = (open(v2).unwrap(), open(v3).unwrap());
    assert!(v3.layout().nodes_by_rank);
    assert!(!v2.layout().nodes_by_rank);
    let flags = u64::from_le_bytes(
        monaco().1[HEADER_V3_LAYOUT_FLAGS..HEADER_V3_LAYOUT_FLAGS + 8]
            .try_into()
            .unwrap(),
    );
    assert_ne!(flags & u64::from(LAYOUT_NODES_BY_RANK), 0);
    let names = v3
        .section_sizes()
        .into_iter()
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    assert!(!names.contains(&"CchRank"));
    assert!(names.contains(&"CchCellTree"));
    let view = v3.view();
    let ranks = view.cch_ranks().unwrap();
    assert!(
        ranks
            .iter()
            .enumerate()
            .all(|(node, rank)| node as u32 == *rank)
    );
    // The tree: post-order, every cell one range, the root ending at the
    // last rank, and the cells' ranges nested in their parents'.
    let tree = v3.cell_tree();
    assert!(tree.len() > 1, "{}", tree.len());
    let root = tree.last().unwrap();
    assert_eq!(root.parent, NO_PARENT);
    assert_eq!(root.end_rank as usize, view.node_count);
    for entry in &tree[..tree.len() - 1] {
        let parent = &tree[entry.parent as usize];
        assert!(parent.chains_end <= entry.first_rank && entry.end_rank <= parent.separator_start);
    }
    // Format 2 keeps its stored ranks.
    assert!(v2.cell_tree().is_empty());
    assert_eq!(v2.view().cch_ranks().unwrap().len(), v2.view().node_count);
}

fn with_cell_tree(edit: impl FnOnce(&mut Vec<CellTreeEntry>)) -> RawPackage {
    let mut raw = format_3();
    let at = raw.position(Section::CchCellTree.id()).unwrap();
    let mut tree = raw.sections[at]
        .bytes
        .as_chunks::<CELL_TREE_ENTRY_BYTES>()
        .0
        .iter()
        .map(CellTreeEntry::from_bytes)
        .collect::<Vec<_>>();
    edit(&mut tree);
    raw.sections[at].bytes = tree.into_iter().flat_map(CellTreeEntry::to_bytes).collect();
    raw
}

#[test]
fn the_cell_tree_is_checked() {
    let invalid = |raw: &RawPackage| {
        let error = open_error(raw);
        assert!(error.contains("cell tree is invalid"), "{error}");
    };
    // The unchanged tree opens.
    open(&with_cell_tree(|_| {}).encode()).unwrap();
    // A root that stops short of the last rank.
    invalid(&with_cell_tree(|tree| {
        tree.last_mut().unwrap().end_rank -= 1
    }));
    // A root with a parent.
    invalid(&with_cell_tree(|tree| tree.last_mut().unwrap().parent = 0));
    // A child that names itself, or a cell after it, or none, as parent.
    invalid(&with_cell_tree(|tree| tree[0].parent = 0));
    invalid(&with_cell_tree(|tree| tree[0].parent = NO_PARENT));
    invalid(&with_cell_tree(|tree| {
        let past = tree.len() as u32;
        tree[0].parent = past;
    }));
    // Ranges out of order, or leaving a gap between siblings.
    invalid(&with_cell_tree(|tree| {
        let entry = &mut tree[0];
        entry.chains_end = entry.separator_start + 1;
    }));
    invalid(&with_cell_tree(|tree| tree[0].end_rank += 1));
    invalid(&with_cell_tree(|tree| tree[0].first_rank += 1));
    // Children out of post-order.
    invalid(&with_cell_tree(|tree| tree.swap(0, 1)));
    // A ragged section is refused by its element size.
    let mut raw = format_3();
    let at = raw.position(Section::CchCellTree.id()).unwrap();
    raw.sections[at].bytes.pop();
    assert!(open(&raw.encode()).is_err());
}

#[test]
fn the_rank_layout_and_the_cell_tree_come_together() {
    // The layout without its tree.
    let mut raw = format_3();
    let at = raw.position(Section::CchCellTree.id()).unwrap();
    raw.sections.remove(at);
    assert!(open_error(&raw).contains("missing"), "{}", open_error(&raw));
    // The tree without the layout.
    let mut raw = format_3();
    raw.header[HEADER_V3_LAYOUT_FLAGS] &= !(LAYOUT_NODES_BY_RANK as u8);
    assert!(
        open_error(&raw).contains("against its rule"),
        "{}",
        open_error(&raw)
    );
    // A stored rank vector is retired in format 3.
    let mut raw = format_3();
    let at = raw
        .sections
        .iter()
        .position(|section| section.id > Section::CchRank.id())
        .unwrap();
    let node_count = open(&monaco().1).unwrap().view().node_count;
    raw.sections.insert(
        at,
        RawSection {
            id: Section::CchRank.id(),
            param: 0,
            flags: SECTION_IDENTITY,
            element_bytes: 4,
            bytes: (0..node_count as u32).flat_map(u32::to_le_bytes).collect(),
        },
    );
    assert!(open_error(&raw).contains("retired"), "{}", open_error(&raw));
}

/// The u64 words of section `id`.
fn words(raw: &RawPackage, section: Section) -> Vec<u64> {
    let at = raw.position(section.id()).unwrap();
    raw.sections[at]
        .bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect()
}

fn with_words(section: Section, edit: impl FnOnce(&mut Vec<u64>)) -> RawPackage {
    let mut raw = format_3();
    let mut values = words(&raw, section);
    edit(&mut values);
    let at = raw.position(section.id()).unwrap();
    raw.sections[at].bytes = values.into_iter().flat_map(u64::to_le_bytes).collect();
    raw
}

fn with_u32s(section: Section, edit: impl FnOnce(&mut Vec<u32>)) -> RawPackage {
    let mut raw = format_3();
    let at = raw.position(section.id()).unwrap();
    let mut values = raw.sections[at]
        .bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect::<Vec<_>>();
    edit(&mut values);
    raw.sections[at].bytes = values.into_iter().flat_map(u32::to_le_bytes).collect();
    raw
}

#[test]
fn format_3_widens_offsets_and_cost_tuples_and_puts_the_grid_on_the_lattice() {
    let (v2, v3) = (open(&monaco().0).unwrap(), open(&monaco().1).unwrap());
    let names = |file: &PackageFile| {
        file.section_sizes()
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    let (names_2, names_3) = (names(&v2), names(&v3));
    for (narrow, wide) in [
        ("ShapeStart", "ShapeStart64"),
        ("AttrClassStart", "AttrClassStart64"),
        ("StringStart", "StringStart64"),
        ("SharedInfoCostTuple", "SharedInfoCostTuple32"),
        ("RequestGrid", "GridBlocks"),
        ("GridCellStart", "GridBlockCellStart"),
    ] {
        assert!(
            names_2.contains(&narrow) && !names_2.contains(&wide),
            "{narrow}"
        );
        assert!(
            names_3.contains(&wide) && !names_3.contains(&narrow),
            "{wide}"
        );
    }
    assert_eq!(v3.params().request_grid_spacing, Some([1_440, 1_440]));

    // Shapes and cost tuples read the same through the correspondence.
    let map = monaco_correspondence();
    let (a, b) = (v2.view(), v3.view());
    let (mut shape_2, mut shape_3) = (Vec::new(), Vec::new());
    for edge in 0..b.edge_count {
        shape_2.clear();
        shape_3.clear();
        a.edge_shape(map.edge[edge], &mut shape_2);
        b.edge_shape(edge as u32, &mut shape_3);
        assert_eq!(shape_2, shape_3, "edge {edge}");
    }
    let mut tuple_in_2 = std::collections::HashMap::new();
    for shared in 0..v3.counts().shared_info_count {
        let tuple = b.cost_tuple(shared);
        let twin = a.cost_tuple(map.shared[shared] as usize);
        assert_eq!(*tuple_in_2.entry(tuple).or_insert(twin), twin, "{shared}");
        assert_eq!(b.si_cost_flags[tuple], a.si_cost_flags[twin], "{shared}");
        assert_eq!(
            b.si_cost_classes[tuple], a.si_cost_classes[twin],
            "{shared}"
        );
    }

    // Monaco fits one lattice block; every edge with a shape is an entry.
    let blocks = words(&format_3(), Section::GridBlocks);
    assert!(!blocks.is_empty() && blocks.len() <= 8, "{blocks:?}");
    assert_eq!(blocks[1], 0);
}

#[test]
fn wide_offsets_are_checked() {
    let refused = |raw: RawPackage| assert!(open(&raw.encode()).is_err());
    open(&with_words(Section::ShapeStart64, |_| {}).encode()).unwrap();
    for section in [
        Section::ShapeStart64,
        Section::AttrClassStart64,
        Section::StringStart64,
    ] {
        // Past the end, past 4 GiB, out of order, or not from 0.
        refused(with_words(section, |starts| {
            *starts.last_mut().unwrap() += 1
        }));
        refused(with_words(section, |starts| {
            *starts.last_mut().unwrap() = 1 << 32
        }));
        refused(with_words(section, |starts| starts[1] = u64::MAX));
        refused(with_words(section, |starts| starts[0] = 1));
    }
    assert!(
        open_error(&with_words(Section::ShapeStart64, |starts| {
            *starts.last_mut().unwrap() += 1
        }))
        .contains("shape offsets")
    );
    // A cost tuple row past the tuples.
    let error = open_error(&with_u32s(Section::SharedInfoCostTuple32, |rows| {
        rows[0] = 1 << 20
    }));
    assert!(error.contains("costing tuples"), "{error}");
}

#[test]
fn the_lattice_grid_is_checked() {
    let inconsistent = |raw: RawPackage| {
        let error = open_error(&raw);
        assert!(error.contains("request sections"), "{error}");
    };
    let blocks = words(&format_3(), Section::GridBlocks);
    let entries = with_u32s(Section::GridEntries, |_| {});
    let entry_count = entries.sections[entries.position(Section::GridEntries.id()).unwrap()]
        .bytes
        .len() as u64
        / 4;
    // An empty block after the last, with its starts, opens.
    let with_block = |key: u64, base: u64| {
        let mut raw = with_words(Section::GridBlocks, |blocks| blocks.extend([key, base]));
        let at = raw.position(Section::GridBlockCellStart.id()).unwrap();
        raw.sections[at].bytes.extend(vec![0u8; 4097 * 4]);
        raw
    };
    let last_key = blocks[blocks.len() - 2];
    open(&with_block(last_key + 1, entry_count).encode()).unwrap();
    // The same block twice, or out of key order.
    inconsistent(with_block(last_key, entry_count));
    inconsistent(with_block(blocks[0] - 1, entry_count));
    // A base that leaves a gap or overlaps.
    inconsistent(with_block(last_key + 1, entry_count + 1));
    inconsistent(with_words(Section::GridBlocks, |blocks| blocks[1] = 1));
    // Starts that don't end at the entry count, fall back, or don't come
    // 4,097 to a block.
    inconsistent(with_u32s(Section::GridBlockCellStart, |starts| {
        *starts.last_mut().unwrap() += 1
    }));
    inconsistent(with_u32s(Section::GridBlockCellStart, |starts| {
        starts[1] = u32::MAX
    }));
    inconsistent(with_u32s(Section::GridBlockCellStart, |starts| {
        starts[0] = 1
    }));
    inconsistent(with_u32s(Section::GridBlockCellStart, |starts| {
        starts.pop();
    }));
    // A half block entry is refused by its element size.
    let mut raw = format_3();
    let at = raw.position(Section::GridBlocks.id()).unwrap();
    let len = raw.sections[at].bytes.len();
    raw.sections[at].bytes.truncate(len - 8);
    assert!(open(&raw.encode()).is_err());

    // The spacing must be stated and divide a degree.
    let set_spacing = |value: Option<u64>| {
        with_params(|entries| {
            entries.retain(|entry| entry.0 != param_key::REQUEST_GRID_SPACING);
            if let Some(value) = value {
                let at = entries.partition_point(|entry| entry.0 < param_key::REQUEST_GRID_SPACING);
                entries.insert(
                    at,
                    (
                        param_key::REQUEST_GRID_SPACING,
                        PARAM_MUST_UNDERSTAND,
                        value,
                    ),
                );
            }
        })
    };
    open(&set_spacing(Some(1_440 | 1_440 << 32)).encode()).unwrap();
    assert!(open_error(&set_spacing(None)).contains("missing"));
    for bad in [0, 1_440, 1_440 << 32, 7 | 1_440 << 32] {
        let error = open_error(&set_spacing(Some(bad)));
        assert!(error.contains("spacing"), "{bad}: {error}");
    }
}

/// Monaco in format 3 without stored potentials, once.
fn monaco_without_potentials() -> &'static [u8] {
    static PACKAGE: OnceLock<Vec<u8>> = OnceLock::new();
    PACKAGE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let output = dir.path().join("monaco-bare.mrt");
        let request = CompileRequest::new(&pbf, &output)
            .country("MC")
            .stored_potentials(StoredPotentials::none());
        compile(&request, &CancelToken::new(), |_| {}).unwrap();
        std::fs::read(&output).unwrap()
    })
}

/// The whole topology and a metric's every weight, which packages stored
/// before the search arcs (`Section::CchSearchArcs`).
const TOPOLOGY_POTENTIALS: [Section; 3] =
    [Section::CchFirstUp, Section::CchUpHead, Section::CchMetric];

/// Format-3 Monaco as versions before the search arcs wrote it: the
/// topology and the drive column's metric.
fn format_3_with_topology_potentials() -> RawPackage {
    static PACKAGE: OnceLock<RawPackage> = OnceLock::new();
    PACKAGE
        .get_or_init(|| {
            use wayfarer_package::cch::{CchArcs, CchGraph, CustomizationArrays, customize};
            fn bytes<const N: usize>(values: impl Iterator<Item = [u8; N]>) -> Vec<u8> {
                values.flatten().collect()
            }
            let bare = monaco_without_potentials();
            let package = open(bare).unwrap();
            let view = package.view();
            let graph = CchGraph {
                first_out: view.first_out,
                edge_target: view.edge_targets(),
                lone_in_edge: view.lone_in_edge,
                lone_in_present: view.lone_in_present,
            };
            let arcs = CchArcs::build(&graph, None).unwrap();
            let arrays = CustomizationArrays::build(&graph, &arcs).unwrap();
            let (up, down) = customize(&arcs, &arrays, &view.edge_cost[..view.edge_count]);
            let mut raw = RawPackage::parse(bare).unwrap();
            let mut add = |section: Section, param, bytes| {
                raw.sections.retain(|old| old.id != section.id());
                raw.sections.push(RawSection {
                    id: section.id(),
                    param,
                    flags: section.format_3_flags(),
                    element_bytes: section.element_bytes() as u32,
                    bytes,
                });
                raw.sections.sort_by_key(|section| section.id);
                raw.encode()
            };
            add(
                Section::CchFirstUp,
                0,
                bytes(arcs.first_up.iter().map(|value| value.to_le_bytes())),
            );
            add(
                Section::CchUpHead,
                0,
                bytes(arcs.up_head.iter().map(|value| value.to_le_bytes())),
            );
            let encoded = add(
                Section::CchMetric,
                1,
                bytes(up.iter().chain(&down).map(|value| value.to_le_bytes())),
            );
            // The directory hashes the arcs of each cell too.
            let directory = open(&encoded)
                .unwrap()
                .build_cell_directory(&CELL_LEVEL_NODES)
                .unwrap()
                .unwrap();
            add(Section::CellDirectory, 0, directory.to_bytes());
            raw
        })
        .clone()
}

#[test]
fn format_3_stores_search_arcs_outside_the_identity() {
    let (_, v3) = monaco();
    let bare = monaco_without_potentials();
    let (stored, built) = (open(v3).unwrap(), open(bare).unwrap());
    // Derived data: the same identity, other bytes.
    assert_eq!(stored.dataset_hash(), built.dataset_hash());
    assert_ne!(stored.content_hash(), built.content_hash());
    assert!(stored.has_section(Section::CchSearchArcs));
    assert!(!built.has_section(Section::CchSearchArcs));
    // The topology is the engine's to build when it needs it.
    for section in TOPOLOGY_POTENTIALS {
        assert!(!stored.has_section(section), "{section:?}");
    }
    // Neither required nor in the identity; its parameter names the columns
    // wheeled and foot routes run on.
    let raw = format_3();
    let entry = &raw.sections[raw.position(Section::CchSearchArcs.id()).unwrap()];
    assert_eq!((entry.flags, entry.param), (0, turn_floor_param(0b11)));
    assert_eq!(entry.element_bytes, 4);
    // Every other section is the same bytes.
    let without_arcs = |raw: &RawPackage| {
        raw.sections
            .iter()
            .filter(|section| section.id != Section::CchSearchArcs.id())
            .map(|section| (section.id, section.param, section.bytes.clone()))
            .collect::<Vec<_>>()
    };
    let bare_raw = RawPackage::parse(bare).unwrap();
    assert_eq!(bare_raw.sections.len() + 1, raw.sections.len());
    assert!(without_arcs(&bare_raw) == without_arcs(&raw));
    // Fewer arcs than the topology has, and `verify` finds them the ones the
    // graph gives.
    let old = open(&format_3_with_topology_potentials().encode()).unwrap();
    assert_eq!(old.dataset_hash(), stored.dataset_hash());
    let topology_arcs = old.view().cch_up_head.len();
    for column in 0..2 {
        let arcs = stored.view().stored_search_arcs(column).unwrap();
        assert!((1..topology_arcs).contains(&arcs.arc_count()));
    }
    assert!(stored.view().stored_search_arcs(2).is_none());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("routing.mrt");
    std::fs::write(&path, v3).unwrap();
    PackageFile::verify(&path).unwrap();
}

#[test]
fn stored_search_arcs_are_checked() {
    let id = Section::CchSearchArcs.id();
    let invalid = |raw: &RawPackage| {
        let error = open_error(raw);
        assert!(error.contains("stored CCH search arcs"), "{error}");
    };
    // A part's end past the section, a block that starts elsewhere, a
    // section cut short, a column the package doesn't have.
    invalid(&with_stored(id, |bytes| bytes[3] = 0x7f));
    invalid(&with_stored(id, |bytes| bytes[16] ^= 1));
    invalid(&with_stored(id, |bytes| bytes.truncate(bytes.len() - 4)));
    let mut raw = format_3();
    let at = raw.position(id).unwrap();
    raw.sections[at].param = turn_floor_param(0b10001);
    invalid(&raw);
    // Another revision's turn floors are none of this build's business.
    let mut raw = format_3();
    raw.sections[at].param = (TURN_FLOOR_REVISION + 1) << 16 | 0b11;
    let other = open(&raw.encode()).unwrap();
    assert!(!other.has_section(Section::CchSearchArcs));
    assert_eq!(other.view().cch_search_columns, 0);
    // Without the rank layout there are no search arcs.
    let mut raw = format_3();
    raw.sections
        .retain(|section| section.id != Section::CchCellTree.id());
    raw.header[HEADER_V3_LAYOUT_FLAGS] &= !(LAYOUT_NODES_BY_RANK as u8);
    invalid(&raw);
    // A weight that is not the metric's passes open, not verify. The last
    // word is a weight of the last node with arcs.
    let raw = with_stored(id, |bytes| {
        let last = bytes.len() / 4 - 1;
        set_f32(bytes, last, 1.25e6);
    });
    let bytes = raw.encode();
    open(&bytes).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changed.mrt");
    std::fs::write(&path, &bytes).unwrap();
    let Err(error) = PackageFile::verify(&path) else {
        panic!("verify passed");
    };
    assert!(error.to_string().contains("not the one"), "{error}");
}

#[allow(deprecated)]
#[test]
fn stored_potentials_route_as_built_ones_do() {
    let (_, v3) = monaco();
    let bare = monaco_without_potentials();
    // Search arcs; none; the topology and a metric, as before them.
    let old = format_3_with_topology_potentials().encode();
    let packages =
        [v3, bare, &old].map(|bytes| Arc::new(RoutingPackage::from_bytes(bytes).unwrap()));
    let engines = packages.clone().map(RoutingEngine::from_package);
    let points = points();
    let as_json = |result: &dyn erased::Json| {
        let mut value = result.json();
        zero_timings(&mut value);
        value
    };
    let without_counts = |mut value: serde_json::Value| {
        without_search_counts(&mut value);
        value
    };
    // Wheeled and on foot read their search arcs, tracked customizes an own
    // metric; on the stored topology only wheeled finds its metric.
    for profile in [
        MobilityProfile::Default,
        MobilityProfile::Wheeled,
        MobilityProfile::OnFoot,
        MobilityProfile::Tracked,
    ] {
        for from in &points {
            for to in &points {
                let [a, b, c] = [0, 1, 2].map(|at| {
                    match engines[at].route(RouteRequest::new(*from, *to, profile)) {
                        Ok(route) => as_json(&route),
                        Err(failure) => {
                            let mut value = as_json(&*failure.diagnostics);
                            value["error"] = format!("{:?}", failure.error).into();
                            value
                        }
                    }
                });
                assert_same(&a, &b, &format!("{profile:?} {from:?} -> {to:?}"));
                // The old metric counts no turn floors.
                let [b, c] = [b, c].map(without_counts);
                assert_same(&c, &b, &format!("{profile:?} {from:?} -> {to:?}, topology"));
            }
        }
    }
    for profile in ["wheeled", "on_foot"] {
        let [a, b, c] = [0, 1, 2].map(|at| {
            let request: RouteMatrixRequest = serde_json::from_value(serde_json::json!({
                "sources": points.iter().map(|p| serde_json::json!({"lat": p.lat, "lng": p.lng})).collect::<Vec<_>>(),
                "targets": points.iter().map(|p| serde_json::json!({"lat": p.lat, "lng": p.lng})).collect::<Vec<_>>(),
                "profile": profile,
            }))
            .unwrap();
            as_json(&engines[at].matrix(request))
        });
        assert_same(&a, &b, &format!("the {profile} matrix"));
        let [b, c] = [b, c].map(without_counts);
        assert_same(&c, &b, &format!("the {profile} matrix, topology"));
    }
    // The stored topology and metric hold no heap. Tracked routes built the
    // topology beside the search arcs, whose columns hold none.
    let [arcs, built, stored] = packages.map(|package| package.prepare_potentials().unwrap());
    for stats in [&arcs, &stored] {
        assert_eq!(
            (stats.node_count, stats.arc_count, stats.column_count),
            (built.node_count, built.arc_count, built.column_count)
        );
        assert!(
            stats.heap_bytes < built.heap_bytes,
            "{} >= {}",
            stats.heap_bytes,
            built.heap_bytes
        );
    }
    // Without a request for other costs, search arcs need no topology.
    let package = RoutingPackage::from_bytes(v3).unwrap();
    let stats = package.prepare_potentials().unwrap();
    assert_eq!(
        (stats.arc_count, stats.column_count, stats.heap_bytes),
        (0, 2, 0)
    );
}

/// Format 3 with the stored section `id`'s bytes changed by `edit`.
fn with_stored(id: u32, edit: impl FnOnce(&mut Vec<u8>)) -> RawPackage {
    let mut raw = format_3();
    let at = raw.position(id).unwrap();
    edit(&mut raw.sections[at].bytes);
    raw
}

/// [`with_stored`] on [`format_3_with_topology_potentials`].
fn with_topology(id: u32, edit: impl FnOnce(&mut Vec<u8>)) -> RawPackage {
    let mut raw = format_3_with_topology_potentials();
    let at = raw.position(id).unwrap();
    edit(&mut raw.sections[at].bytes);
    raw
}

fn set_f32(bytes: &mut [u8], index: usize, value: f32) {
    bytes[4 * index..4 * index + 4].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn stored_topologies_and_metrics_are_checked() {
    let metric = Section::CchMetric.id();
    let first_up = Section::CchFirstUp.id();
    let up_head = Section::CchUpHead.id();
    // Weights are not negative or NaN (infinity is an unusable arc).
    for weight in [-1.0, f32::NAN] {
        let raw = with_topology(metric, |bytes| set_f32(bytes, 3, weight));
        assert!(
            open_error(&raw).contains("stored CCH metric"),
            "{}",
            open_error(&raw)
        );
    }
    let weights = open(&format_3_with_topology_potentials().encode())
        .unwrap()
        .view()
        .cch_metric
        .to_vec();
    let finite = weights
        .iter()
        .position(|weight| weight.is_finite())
        .unwrap();
    let raw = with_topology(metric, |bytes| set_f32(bytes, finite, f32::INFINITY));
    let bytes = raw.encode();
    open(&bytes).unwrap();
    // A weight that is not the customized one passes open, not verify.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changed.mrt");
    std::fs::write(&path, &bytes).unwrap();
    let Err(error) = PackageFile::verify(&path) else {
        panic!("verify passed");
    };
    let error = error.to_string();
    assert!(error.contains("not the one"), "{error}");
    // Two weights per arc and column, of columns the package has.
    let raw = with_topology(metric, |bytes| bytes.truncate(bytes.len() - 4));
    assert!(
        open_error(&raw).contains("stored CCH metric"),
        "{}",
        open_error(&raw)
    );
    let mut raw = format_3_with_topology_potentials();
    let at = raw.position(metric).unwrap();
    raw.sections[at].param = 1 << 5;
    assert!(
        open_error(&raw).contains("stored CCH metric"),
        "{}",
        open_error(&raw)
    );
    // A metric needs its topology; the topology goes without a metric.
    let mut raw = format_3_with_topology_potentials();
    raw.sections
        .retain(|section| section.id != first_up && section.id != up_head);
    assert!(
        open_error(&raw).contains("stored CCH"),
        "{}",
        open_error(&raw)
    );
    let mut raw = format_3_with_topology_potentials();
    raw.sections.retain(|section| section.id != metric);
    let engine =
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(&raw.encode()).unwrap()));
    let points = points();
    engine
        .route(RouteRequest::new(
            points[0],
            points[1],
            MobilityProfile::Wheeled,
        ))
        .unwrap();
    // Topology: one entry per node and one more; heads strictly ascend,
    // above their node; a node's heads but its parent are its parent's.
    let raw = with_topology(first_up, |bytes| bytes.truncate(bytes.len() - 8));
    assert!(
        open_error(&raw).contains("stored CCH topology"),
        "{}",
        open_error(&raw)
    );
    let package = open(&format_3_with_topology_potentials().encode()).unwrap();
    let view = package.view();
    let node = (0..view.node_count)
        .find(|x| view.cch_first_up[x + 1] - view.cch_first_up[*x] >= 2)
        .unwrap();
    let start = view.cch_first_up[node] as usize;
    let heads = [view.cch_up_head[start], view.cch_up_head[start + 1]];
    let set_u32 = |bytes: &mut Vec<u8>, index: usize, value: u32| {
        bytes[4 * index..4 * index + 4].copy_from_slice(&value.to_le_bytes());
    };
    for (index, value) in [
        (start, node as u32),
        (start, heads[1]),
        (start + 1, heads[0]),
        (start + 1, view.node_count as u32),
    ] {
        let raw = with_topology(up_head, |bytes| set_u32(bytes, index, value));
        assert!(
            open_error(&raw).contains("stored CCH topology"),
            "{index} {value}: {}",
            open_error(&raw)
        );
    }
    // A head its parent lacks: the node's last head, raised past every
    // head of the parent.
    let parent = heads[0] as usize;
    let last = view.cch_first_up[node + 1] as usize - 1;
    let parent_heads = &view.cch_up_head
        [view.cch_first_up[parent] as usize..view.cch_first_up[parent + 1] as usize];
    let missing = (view.cch_up_head[last] + 1..view.node_count as u32)
        .find(|head| parent_heads.binary_search(head).is_err());
    if let Some(missing) = missing {
        let raw = with_topology(up_head, |bytes| set_u32(bytes, last, missing));
        assert!(
            open_error(&raw).contains("stored CCH topology"),
            "{}",
            open_error(&raw)
        );
    }
    // Without the rank layout there is no stored topology.
    let mut raw = format_3_with_topology_potentials();
    raw.sections
        .retain(|section| section.id != Section::CchCellTree.id());
    raw.header[HEADER_V3_LAYOUT_FLAGS] &= !(LAYOUT_NODES_BY_RANK as u8);
    assert!(
        open_error(&raw).contains("stored CCH topology"),
        "{}",
        open_error(&raw)
    );
}

/// The entries of the format-3 Monaco package's cell directory.
fn directory_entries(raw: &RawPackage) -> Vec<CellEntry> {
    let at = raw.position(Section::CellDirectory.id()).unwrap();
    raw.sections[at]
        .bytes
        .as_chunks::<CELL_ENTRY_BYTES>()
        .0
        .iter()
        .map(|bytes| CellEntry::from_bytes(bytes).unwrap())
        .collect()
}

fn with_directory(edit: impl FnOnce(&mut Vec<CellEntry>)) -> RawPackage {
    let mut raw = format_3();
    let mut entries = directory_entries(&raw);
    edit(&mut entries);
    let at = raw.position(Section::CellDirectory.id()).unwrap();
    raw.sections[at].bytes = entries.into_iter().flat_map(CellEntry::to_bytes).collect();
    raw
}

#[test]
fn format_3_writes_a_cell_directory_outside_the_identity() {
    let raw = format_3();
    let at = raw.position(Section::CellDirectory.id()).unwrap();
    let entry = &raw.sections[at];
    assert_eq!((entry.flags, entry.param), (0, 0));
    assert_eq!(entry.element_bytes as usize, CELL_ENTRY_BYTES);
    // Written after the cell tree, before the stored potentials (by id).
    assert!(raw.position(Section::CchCellTree.id()).unwrap() < at);
    assert!(raw.position(Section::CchSearchArcs.id()).unwrap() > at);
    // Two levels, each tiling the ranks: Monaco is one cell after the chain
    // nodes no cell owns.
    let package = open(&monaco().1).unwrap();
    let directory = package.cell_directory().expect("a cell directory");
    assert_eq!(directory.level_count(), 2);
    let tree = package.cell_tree();
    let view = package.view();
    for level in 0..2 {
        let entries = directory.level(level);
        let cells = entries.iter().filter(|entry| entry.is_cell()).count();
        assert!(cells >= 1, "level {level}");
        let last = directory.ranges(level, entries.len() - 1);
        assert_eq!(last.nodes.end as usize, view.node_count);
        assert_eq!(last.edges.end as usize, view.edge_count);
        for (index, entry) in entries.iter().enumerate() {
            let ranges = directory.ranges(level, index);
            assert_eq!(
                u64::from(view.first_out[ranges.nodes.start as usize]),
                ranges.edges.start
            );
            if entry.is_cell() {
                let subtree = tree[entry.tree_node as usize];
                assert_eq!(u64::from(subtree.first_rank), ranges.nodes.start);
            } else {
                assert_eq!(entry.tree_node, NO_TREE_NODE);
            }
            // Its edges use no shared info past its range: shared infos
            // follow their first edge.
            for edge in ranges.edges.clone() {
                assert!(u64::from(view.edge_shared_info[edge as usize]) < ranges.shared.end);
            }
        }
    }
    // Derived data: without it the package opens with the same identity.
    let mut bare = format_3();
    bare.sections.remove(at);
    let bare = open(&bare.encode()).unwrap();
    assert_eq!(bare.dataset_hash(), package.dataset_hash());
    assert!(bare.cell_directory().is_none());
    // `verify` rebuilds it and finds it the same.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("routing.mrt");
    std::fs::write(&path, &monaco().1).unwrap();
    PackageFile::verify(&path).unwrap();
}

#[test]
fn the_cell_directory_is_checked() {
    let invalid = |raw: &RawPackage| {
        let error = open_error(raw);
        assert!(error.contains("cell directory is invalid"), "{error}");
    };
    open(&with_directory(|_| {}).encode()).unwrap();
    let first_cell = directory_entries(&format_3())
        .iter()
        .position(|entry| entry.flags == CELL_FLAG_SUBTREE)
        .unwrap();
    // Edges that don't start at the cell's first node's.
    invalid(&with_directory(|entries| {
        entries[first_cell].edge_start += 1
    }));
    // A cell naming a subtree that starts elsewhere, or none.
    invalid(&with_directory(|entries| entries[first_cell].tree_node = 0));
    invalid(&with_directory(|entries| {
        entries[first_cell].tree_node = NO_TREE_NODE
    }));
    // A top run naming a subtree; an unknown flag.
    invalid(&with_directory(|entries| {
        let top = entries.iter().position(|entry| !entry.is_cell()).unwrap();
        entries[top].tree_node = 0;
    }));
    invalid(&with_directory(|entries| entries[first_cell].flags |= 4));
    // Levels out of order, a level that doesn't start at zero, starts past
    // the totals.
    invalid(&with_directory(|entries| entries.reverse()));
    invalid(&with_directory(|entries| {
        entries.remove(0);
    }));
    invalid(&with_directory(|entries| {
        entries.last_mut().unwrap().shape_start = u64::MAX
    }));
    invalid(&with_directory(Vec::clear));
    // Reserved bytes must be zero.
    let mut raw = format_3();
    let at = raw.position(Section::CellDirectory.id()).unwrap();
    raw.sections[at].bytes[CELL_ENTRY_BYTES - 1] = 1;
    invalid(&raw);
    // A directory needs the rank layout.
    let mut raw = format_3();
    raw.sections
        .retain(|section| section.id != Section::CchCellTree.id());
    raw.header[HEADER_V3_LAYOUT_FLAGS] &= !(LAYOUT_NODES_BY_RANK as u8);
    raw.sections
        .retain(|section| section.id != Section::CchSearchArcs.id());
    invalid(&raw);
    // A hash that is not the cell's bytes' passes open, not verify.
    let raw = with_directory(|entries| entries[first_cell].hash = [7; CELL_HASH_BYTES]);
    let bytes = raw.encode();
    open(&bytes).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changed.mrt");
    std::fs::write(&path, &bytes).unwrap();
    let Err(error) = PackageFile::verify(&path) else {
        panic!("verify passed");
    };
    assert!(error.to_string().contains("cell directory"), "{error}");
}

/// Monaco's directory cut finer than a compile cuts it, so it has many
/// cells: levels of at most 256 and 1,024 nodes.
const FINE_LEVELS: [u32; 2] = [256, 1024];

#[test]
fn every_cell_passes_the_checks_open_runs_and_the_cells_cover_the_package() {
    let package = open(&monaco().1).unwrap();
    let lone_edges = package.view().lone_in_edge.len();
    for directory in [
        package.cell_directory().unwrap(),
        package.build_cell_directory(&FINE_LEVELS).unwrap().unwrap(),
    ] {
        for level in 0..directory.level_count() {
            let entries = directory.level(level);
            let mut lone = 0;
            for index in 0..entries.len() {
                package.check_cell(&directory, level, index).unwrap();
                let ranges = directory.ranges(level, index);
                let range = |r: std::ops::Range<u64>| r.start as usize..r.end as usize;
                lone += package
                    .check_ranges(
                        range(ranges.nodes),
                        range(ranges.edges),
                        range(ranges.shared),
                    )
                    .unwrap();
            }
            // The entries' out-edges are every edge once.
            assert_eq!(lone, lone_edges, "level {level}");
        }
    }
    let fine = package.build_cell_directory(&FINE_LEVELS).unwrap().unwrap();
    assert!(fine.level(0).iter().filter(|entry| entry.is_cell()).count() > 4);
    // A range past the package is refused, not a panic.
    let c = package.counts();
    assert!(
        package
            .check_ranges(0..c.node_count + 1, 0..0, 0..0)
            .is_err()
    );
}

#[test]
fn a_fault_fails_the_cell_that_holds_it_and_no_other() {
    let package = open(&monaco().1).unwrap();
    let directory = package.build_cell_directory(&FINE_LEVELS).unwrap().unwrap();
    let cells = directory.level(0).len();
    // The entry of level 0 whose ranges hold an id of `kind`.
    let holder = |kind: &str, id: u64| {
        (0..cells)
            .find(|index| {
                let ranges = directory.ranges(0, *index);
                match kind {
                    "node" => ranges.nodes.contains(&id),
                    "edge" => ranges.edges.contains(&id),
                    _ => ranges.shared.contains(&id),
                }
            })
            .unwrap()
    };
    let view = package.view();
    let (edge, node, shared) = (view.edge_count / 2, view.node_count / 3, 7usize);
    // Faults in an entry's own bytes (a bad target would also fail its
    // twin's cell, which reads it).
    let faults: [(Section, &str, usize, Vec<u8>, &str); 5] = [
        (
            Section::EdgeCost,
            "edge",
            edge * 4,
            (-1.0f32).to_le_bytes().to_vec(),
            "costs",
        ),
        (
            Section::EdgeHeadingStart,
            "edge",
            edge * 2,
            400u16.to_le_bytes().to_vec(),
            "headings",
        ),
        // The edge's class, after its block's base, targets and twins.
        (
            Section::EdgeBlocks,
            "edge",
            edge / BLOCK_EDGES * 64 + 4 + 4 * BLOCK_EDGES + edge % BLOCK_EDGES * 2,
            vec![0xff; 2],
            "edge reference",
        ),
        (
            Section::SharedInfoLegalReason,
            "shared",
            shared,
            vec![0xff],
            "legal reasons",
        ),
        (
            Section::NodeSourceIdHigh,
            "node",
            node * 2,
            NO_SOURCE_NODE_HIGH.to_le_bytes().to_vec(),
            "source ids",
        ),
    ];
    for (section, kind, at, value, message) in faults {
        let mut raw = format_3();
        let position = raw.position(section.id()).unwrap();
        raw.sections[position].bytes[at..at + value.len()].copy_from_slice(&value);
        let bytes = raw.encode();
        // `open` refuses it.
        assert!(open(&bytes).is_err(), "{section:?}");
        let broken = PackageFile::from_bytes_unvalidated(&bytes).unwrap();
        let id = match kind {
            "node" => node,
            "edge" => edge,
            _ => shared,
        } as u64;
        let bad = holder(kind, id);
        for index in 0..cells {
            let checked = broken.check_cell(&directory, 0, index);
            if index == bad {
                let error = checked.unwrap_err().to_string();
                assert!(error.contains(message), "{section:?}: {error}");
            } else {
                checked.unwrap_or_else(|error| panic!("{section:?}, cell {index}: {error}"));
            }
        }
    }
}

/// Where `section`'s bytes start in `bytes`, an encoding of `raw`.
fn section_offset(raw: &RawPackage, bytes: &[u8], section: Section) -> usize {
    let wanted = &raw.sections[raw.position(section.id()).unwrap()].bytes;
    (0..bytes.len() - wanted.len())
        .step_by(64)
        .find(|at| &bytes[*at..*at + wanted.len()] == wanted.as_slice())
        .unwrap()
}

#[test]
fn a_verified_package_opens_trusted_until_it_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("routing.mrt");
    let bytes = &monaco().1;
    std::fs::write(&path, bytes).unwrap();
    let verified = PackageFile::verify(&path).unwrap();
    let token = verified.trust_token.clone().unwrap();
    let trusted = PackageValidation::Trusted(token.clone());
    {
        let package = PackageFile::open_with(&path, &trusted).unwrap();
        assert_eq!(package.validation(), ValidationMode::Trusted);
        assert_eq!(package.content_hash(), verified.content_hash);
        assert_eq!(
            PackageFile::open(&path).unwrap().validation(),
            ValidationMode::Full
        );
        // Another file's hash, length, time or build: every check.
        let mut parts = token.split(':').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(parts.len(), 5);
        for (part, value) in [
            (1, "0".repeat(64)),
            (2, "1".into()),
            (3, "7".into()),
            (4, "0.0.0".into()),
        ] {
            let saved = std::mem::replace(&mut parts[part], value);
            let other = PackageValidation::Trusted(parts.join(":"));
            let package = PackageFile::open_with(&path, &other).unwrap();
            assert_eq!(package.validation(), ValidationMode::Full, "part {part}");
            parts[part] = saved;
        }
        for other in [
            PackageValidation::Full,
            PackageValidation::Trusted(String::new()),
        ] {
            let package = PackageFile::open_with(&path, &other).unwrap();
            assert_eq!(package.validation(), ValidationMode::Full);
        }
        // The engine routes on a trusted open as on a full one.
        let opened = |validation: &PackageValidation| {
            let package =
                RoutingPackage::open_with(&path, RoutePackageMemoryProfile::Desktop, validation)
                    .unwrap();
            RoutingEngine::from_package(Arc::new(package))
        };
        let (full, fast) = (opened(&PackageValidation::Full), opened(&trusted));
        assert_eq!(fast.package().validation(), ValidationMode::Trusted);
        let points = points();
        for to in &points[1..] {
            let request = RouteRequest::new(points[0], *to, MobilityProfile::Wheeled);
            let route = |engine: &RoutingEngine| {
                let mut value =
                    serde_json::to_value(engine.route(request.clone()).unwrap()).unwrap();
                zero_timings(&mut value);
                value
            };
            assert_eq!(route(&full), route(&fast));
        }
    }
    // A byte changed in place after the verify, header and table kept: the
    // modification time moves, the token no longer matches, and the full
    // checks refuse the heading.
    let raw = format_3();
    let mut changed = bytes.clone();
    let at = section_offset(&raw, bytes, Section::EdgeHeadingStart);
    changed[at..at + 2].copy_from_slice(&400u16.to_le_bytes());
    std::fs::write(&path, &changed).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let error = PackageFile::open_with(&path, &trusted).unwrap_err();
    assert!(error.to_string().contains("headings"), "{error}");
    // Put back, the bytes are the verified ones but the time isn't.
    std::fs::write(&path, bytes).unwrap();
    let package = PackageFile::open_with(&path, &trusted).unwrap();
    assert_eq!(package.validation(), ValidationMode::Full);
}

/// A terrain over Monaco that rises 2 m per arc second northward (6.5 %).
fn rising_terrain() -> wayfarer_terrain::terrain::Terrain {
    use wayfarer_terrain::lattice::{BLOCK_POSTS, BlockId, Spacing};
    use wayfarer_terrain::terrain::Terrain;
    let mut blocks = Vec::new();
    for bi in 2458..2463 {
        for bj in 415..421 {
            blocks.push(BlockId { bi, bj });
        }
    }
    let mut dm = Vec::new();
    for block in &blocks {
        for q in 0..BLOCK_POSTS {
            dm.push(1_000 + 20 * (block.i0() + (q / 64) as i64 - 157_300) as i32);
        }
    }
    let n = dm.len();
    Terrain::new(
        Spacing::new(120).unwrap(),
        blocks,
        dm,
        vec![0; n],
        vec![0; n],
        vec![0; n],
        vec![0; n],
    )
    .unwrap()
    .with_sources("DEM: synthetic plane")
    .unwrap()
}

/// Monaco compiled with `groups` and heights from [`rising_terrain`]: the
/// package and the terrain hash.
fn monaco_on_rising_terrain(groups: AttributeGroups) -> (Vec<u8>, [u8; 32]) {
    let terrain = rising_terrain();
    let dir = tempfile::tempdir().unwrap();
    let wtr = dir.path().join("monaco.wtr");
    std::fs::write(&wtr, terrain.write()).unwrap();
    let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    let output = dir.path().join("monaco-elevation.mrt");
    let request = CompileRequest::new(&pbf, &output)
        .country("MC")
        .attribute_groups(groups)
        .terrain(&wtr);
    compile(&request, &CancelToken::new(), |_| {}).unwrap();
    (std::fs::read(&output).unwrap(), terrain.hash())
}

/// Monaco with the `elevation` group on [`rising_terrain`], once.
fn monaco_with_elevation() -> &'static (Vec<u8>, [u8; 32]) {
    static PACKAGE: OnceLock<(Vec<u8>, [u8; 32])> = OnceLock::new();
    PACKAGE.get_or_init(|| monaco_on_rising_terrain(AttributeGroups::ELEVATION))
}

/// The `elevation` group stores a record per shared info in the optional section 512,
/// lists the group and names the terrain; nothing else changes, and on a plane that rises
/// northward every long piece climbs the way it heads.
#[test]
fn elevation_is_stored_in_its_optional_section_when_chosen() {
    use wayfarer_package::elevation::SegmentElevation;
    let (bytes, terrain_hash) = monaco_with_elevation();
    let file = open(bytes).unwrap();
    assert!(
        file.params()
            .attribute_groups
            .contains(AttributeGroups::ELEVATION)
    );
    let source = file.metadata().elevation.clone().unwrap();
    assert_eq!(source.terrain_hash_hex, wayfarer_terrain::hex(terrain_hash));
    assert_eq!(
        (source.spacing_ticks, source.sources.as_str()),
        (120, "DEM: synthetic plane")
    );
    let view = file.view();
    let count = file.counts().shared_info_count;
    assert_eq!(view.si_elevation.len(), count * 3);
    let mut shape = Vec::new();
    let mut checked = 0;
    for edge in 0..file.counts().edge_count {
        let record = view.edge_elevation(edge).unwrap();
        assert!(record.is_known());
        view.edge_shape(edge as u32, &mut shape);
        let rise_m = (shape.last().unwrap().lat - shape[0].lat) * 111_200.0;
        let shared = view.edge_shared_info[edge] as usize;
        let info = file
            .request_view()
            .unwrap()
            .leg_shared_info(shared)
            .unwrap();
        if rise_m.abs() > 100.0 && !info.is_bridge && !info.is_tunnel && !info.is_ferry {
            let net = i64::from(record.climb_dm) - i64::from(record.descent_dm);
            assert_eq!(
                net.signum(),
                rise_m.signum() as i64,
                "edge {edge}: {record:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 100, "{checked}");
    // The twin of an edge reads the record reversed.
    let twin = view.edge_twin(0) as usize;
    assert_eq!(
        view.edge_elevation(twin).unwrap(),
        view.edge_elevation(0).unwrap().reversed()
    );

    // Only the section, the parameters and the metadata differ from a build without it,
    // and the plain build has none of them.
    let plain = format_3();
    assert!(plain.position(Section::SegmentElevation.id()).is_none());
    assert!(
        open(&monaco().1)
            .unwrap()
            .view()
            .segment_elevation(0)
            .is_none()
    );
    let with = RawPackage::parse(bytes).unwrap();
    let differing: Vec<_> = with
        .sections
        .iter()
        .filter(|section| {
            plain
                .position(section.id)
                .is_none_or(|at| plain.sections[at].bytes != section.bytes)
        })
        .map(|section| section.id)
        .collect();
    assert_eq!(
        differing,
        [
            Section::Metadata.id(),
            Section::PackageParams.id(),
            // The walking column's arcs weigh its costs with slopes.
            Section::CchSearchArcs.id(),
            Section::SegmentElevation.id(),
        ]
    );
    let at = with.position(Section::SegmentElevation.id()).unwrap();
    assert_eq!(
        with.sections[at].flags,
        wayfarer_package::format::SECTION_IDENTITY
    );
    assert_eq!(
        SegmentElevation::default(),
        SegmentElevation::from_words([0; 3])
    );
}

/// The section and the group come together: either alone is refused, and so is a section
/// of the wrong length.
#[test]
fn elevation_section_and_group_must_agree() {
    let (bytes, _) = monaco_with_elevation();
    let with = RawPackage::parse(bytes).unwrap();
    let params_at = with.position(Section::PackageParams.id()).unwrap();
    let mut unlisted = with.clone();
    let mut params = PackageParams::from_section(&unlisted.sections[params_at].bytes).unwrap();
    params.attribute_groups = AttributeGroups::NONE;
    unlisted.sections[params_at].bytes = params
        .to_section()
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    assert!(
        open_error(&unlisted).contains("elevation"),
        "{}",
        open_error(&unlisted)
    );

    let mut missing = with.clone();
    missing
        .sections
        .remove(missing.position(Section::SegmentElevation.id()).unwrap());
    assert!(
        open_error(&missing).contains("elevation"),
        "{}",
        open_error(&missing)
    );

    let mut short = with.clone();
    let at = short.position(Section::SegmentElevation.id()).unwrap();
    let len = short.sections[at].bytes.len();
    short.sections[at].bytes.truncate(len - 6);
    assert!(
        open_error(&short).contains("three words"),
        "{}",
        open_error(&short)
    );
}

/// With elevation the walking column's search arcs weigh its costs with
/// slopes, and say so; its stored costs stay flat. `verify` checks them, and
/// an engine of other slopes doesn't read them.
#[test]
fn walking_search_arcs_weigh_slopes() {
    use wayfarer_costing::slopes::{WALKING_SLOPE_REVISION, WalkingCosts};
    let (bytes, _) = monaco_with_elevation();
    let raw = RawPackage::parse(bytes).unwrap();
    let at = raw.position(Section::CchSearchArcs.id()).unwrap();
    let param = |slopes| wayfarer_package::search_arcs::param(0b11, slopes).unwrap();
    assert_eq!(raw.sections[at].param, param(WALKING_SLOPE_REVISION));
    // Beside the turn floors' revision, which both kinds of arcs name.
    assert_eq!(param(0), turn_floor_param(0b11));
    let (file, flat) = (open(bytes).unwrap(), open(&monaco().1).unwrap());
    let (view, flat_view) = (file.view(), flat.view());
    let foot = view.profiles.column(MobilityProfile::OnFoot).unwrap();
    let wheeled = view.profiles.column(MobilityProfile::Wheeled).unwrap();
    assert!(view.edge_cost == flat_view.edge_cost);
    // The drive's are what they are without elevation; the walk's are not
    // offered as the flat column's.
    let words = |arcs: Option<wayfarer_package::search_arcs::SearchArcs<'_>>| {
        arcs.map(|arcs| arcs.words().to_vec())
    };
    assert!(
        view.stored_slope_arcs(wheeled, WALKING_SLOPE_REVISION)
            .is_none()
    );
    assert_eq!(
        words(view.stored_search_arcs(wheeled)),
        words(flat_view.stored_search_arcs(wheeled))
    );
    assert!(view.stored_search_arcs(foot).is_none());
    let sloped = view.stored_slope_arcs(foot, WALKING_SLOPE_REVISION);
    assert!(sloped.is_some());
    assert_ne!(words(sloped), words(flat_view.stored_search_arcs(foot)));
    assert!(
        view.stored_slope_arcs(foot, WALKING_SLOPE_REVISION + 1)
            .is_none()
    );
    // Slopes only add to the stored costs, and do on most of these streets.
    let stored = &view.edge_cost[foot * view.edge_count..(foot + 1) * view.edge_count];
    let costs = WalkingCosts::new(&view, MobilityProfile::OnFoot).all();
    assert!(costs.iter().zip(stored).all(|(cost, flat)| cost >= flat));
    let raised = costs.iter().zip(stored).filter(|(cost, flat)| cost > flat);
    assert!(raised.count() * 2 > view.edge_count);

    let dir = tempfile::tempdir().unwrap();
    let verify = |name: &str, raw: &RawPackage| {
        let path = dir.path().join(name);
        std::fs::write(&path, raw.encode()).unwrap();
        // The package crate checks the drive's arcs only: it doesn't know
        // the costing.
        PackageFile::verify(&path).unwrap();
        RoutingPackage::verify(&path)
    };
    verify("stored.mrt", &raw).unwrap();
    // A wrong weight; the last word is one of the walking column's.
    let mut wrong = raw.clone();
    let last = wrong.sections[at].bytes.len() / 4 - 1;
    set_f32(&mut wrong.sections[at].bytes, last, 1.25e6);
    let Err(error) = verify("wrong.mrt", &wrong) else {
        panic!("verify passed");
    };
    assert!(error.to_string().contains("not the ones"), "{error}");
    // Arcs of another revision are another engine's to check.
    let mut newer = wrong.clone();
    newer.sections[at].param = param(WALKING_SLOPE_REVISION + 1);
    verify("newer.mrt", &newer).unwrap();
    // Under other turn floors none of the arcs are read, sloped or not.
    let mut floors = wrong.clone();
    floors.sections[at].param =
        WALKING_SLOPE_REVISION << 24 | (TURN_FLOOR_REVISION + 1) << 16 | 0b11;
    let other = verify("floors.mrt", &floors).map(|_| open(&floors.encode()).unwrap());
    assert!(!other.unwrap().has_section(Section::CchSearchArcs));
    // Slopes need elevation, and a walking column's flat arcs stay readable.
    let mut plain = format_3();
    let plain_at = plain.position(Section::CchSearchArcs.id()).unwrap();
    plain.sections[plain_at].param = param(WALKING_SLOPE_REVISION);
    assert!(open_error(&plain).contains("stored CCH search arcs"));

    // Walks and drives are the same whether the engine reads the arcs, builds
    // the potentials (another revision's, or none stored) or bounds walks
    // with flat arcs, as packages compiled before this did.
    let mut bare = raw.clone();
    bare.sections.remove(at);
    let mut before = raw.clone();
    before.sections[at] = format_3().sections[plain_at].clone();
    verify("before.mrt", &before).unwrap();
    let engines = [&raw, &newer, &bare, &before].map(|raw| {
        let package = RoutingPackage::from_bytes(&raw.encode()).unwrap();
        RoutingEngine::from_package(Arc::new(package))
    });
    let points = points();
    let mut found = 0;
    for profile in [
        MobilityProfile::OnFoot,
        MobilityProfile::Legged,
        MobilityProfile::Wheeled,
    ] {
        for (from, to) in points
            .iter()
            .flat_map(|from| points.iter().map(move |to| (from, to)))
        {
            let [stored, others @ ..] = engines.each_ref().map(|engine| {
                engine
                    .route(RouteRequest::new(*from, *to, profile))
                    .map(|route| (route.cost.to_bits(), route.edge_ids))
                    .map_err(|failure| format!("{:?}", failure.error))
            });
            found += usize::from(stored.is_ok());
            for other in others {
                assert_eq!(stored, other, "{profile:?} {from:?} -> {to:?}");
            }
        }
    }
    assert!(found > 50, "{found}");
}

/// The group needs a terrain, and a terrain needs the group.
#[test]
fn elevation_requests_need_a_terrain() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    let output = dir.path().join("out.mrt");
    let no_terrain =
        CompileRequest::new(&pbf, &output).attribute_groups(AttributeGroups::ELEVATION);
    let error = compile(&no_terrain, &CancelToken::new(), |_| {}).unwrap_err();
    assert_eq!(error.code(), "invalid_request", "{error}");
    let no_group = CompileRequest::new(&pbf, &output).terrain(dir.path().join("x.wtr"));
    let error = compile(&no_group, &CancelToken::new(), |_| {}).unwrap_err();
    assert_eq!(error.code(), "invalid_request", "{error}");
    assert!(!output.exists());
}

/// Monaco (format 3) as side `side` of a virtual seam along its dissection.
fn monaco_seam(side: usize) -> &'static [u8] {
    static SIDES: OnceLock<[Vec<u8>; 2]> = OnceLock::new();
    &SIDES.get_or_init(|| {
        let plain = open(&monaco().1).unwrap();
        [0, 1].map(|side| region::virtual_seam(&plain, side).unwrap())
    })[side]
}

/// `value` without the hashes that name the package.
fn without_package_hashes(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.retain(|key, _| key != "datasetHash" && key != "contentHash");
            map.values_mut().for_each(without_package_hashes);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(without_package_hashes),
        _ => {}
    }
}

/// Leaves out how much a search did: bounds of another tightness give the
/// same routes with other counts.
fn without_search_counts(value: &mut serde_json::Value) {
    const COUNTS: [&str; 7] = [
        "settledNodeCount",
        "visitedEdgeCount",
        "forwardVisitedEdgeCount",
        "backwardVisitedEdgeCount",
        "normalEdgeExpandedCount",
        "inaccessibleEdgeCount",
        "restrictedTransitionCount",
    ];
    match value {
        serde_json::Value::Object(map) => {
            map.retain(|key, _| !COUNTS.contains(&key.as_str()));
            map.values_mut().for_each(without_search_counts);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(without_search_counts),
        _ => {}
    }
}

#[test]
fn a_virtual_seam_states_stubs_and_portals_and_routes_as_before() {
    let plain = open(&monaco().1).unwrap();
    let sides = [0, 1].map(|side| open(monaco_seam(side)).unwrap());
    let views = [sides[0].view(), sides[1].view()];
    let node_count = plain.counts().node_count;
    // Side 0 owns the top cut's first child, side 1 every other node.
    let half = region::dissection_half(&plain).unwrap();
    assert!(!half.is_empty() && (half.len()) < node_count);
    for node in 0..node_count as u32 {
        assert_eq!(views[0].is_stub(node), !half.contains(&node), "node {node}");
        assert_eq!(views[1].is_stub(node), half.contains(&node), "node {node}");
    }
    assert!(!plain.view().is_stub(0));
    // Both sides list the same portal edges, in opposite directions, and
    // each reference names its edge.
    let count = views[0].portal_edge_count();
    assert!(count > 0);
    assert_eq!(views[1].portal_edge_count(), count);
    for index in 0..count {
        let (a, b) = (views[0].portal_edge(index), views[1].portal_edge(index));
        assert_eq!((a.edge, a.neighbour, b.neighbour), (b.edge, 0, 0));
        assert_ne!(a.entering(), b.entering());
        let reference = views[0].portal_ref(index);
        assert_eq!(reference, views[1].portal_ref(index));
        assert_eq!(reference, views[0].portal_ref_of_edge(a.edge as usize));
        if reference.from_node != PORTAL_REF_NO_NODE || reference.to_node != PORTAL_REF_NO_NODE {
            assert!(
                views[0].edges_of_portal_ref(reference).contains(&a.edge),
                "{reference:?}"
            );
        }
    }
    // The region info: the owned nodes' extent, ids that name each other,
    // the dissection rule and the stub flag.
    let regions = [0, 1].map(|side| *sides[side].region_info().unwrap());
    let neighbours = [0, 1].map(|side| sides[side].region_neighbours().unwrap());
    for side in [0, 1] {
        let region = regions[side];
        assert_eq!(region.flags, REGION_HAS_NODE_OWNER);
        assert_eq!(
            (region.cut_rule, region.cut_param),
            (cut_rule::DISSECTION_CELL, 1)
        );
        assert_eq!(region.bundle_id, regions[1 - side].bundle_id);
        assert_ne!(region.region_id, [0; 16]);
        assert_eq!(neighbours[side].len(), 1);
        let neighbour = neighbours[side][0];
        assert_eq!(neighbour.region_id, regions[1 - side].region_id);
        assert_eq!(neighbour.identity_hash, [0; 32]);
        assert_eq!(
            (neighbour.portal_count, neighbour.unmatched_count),
            (count as u32, 0)
        );
        let view = &views[side];
        let [min_lat, min_lng, max_lat, max_lng] = region.extent_e7;
        for node in (0..node_count as u32).filter(|node| !view.is_stub(*node)) {
            let (lat, lng) = view.node_e7(node);
            assert!((min_lat..=max_lat).contains(&lat) && (min_lng..=max_lng).contains(&lng));
        }
    }
    assert_ne!(regions[0].extent_e7, plain.region_info().unwrap().extent_e7);
    // The stubs and portals are in the identity, the neighbours not; the
    // flags say so. Every other section keeps its bytes.
    assert_ne!(sides[0].dataset_hash(), plain.dataset_hash());
    assert_ne!(sides[0].dataset_hash(), sides[1].dataset_hash());
    let raw = RawPackage::parse(monaco_seam(0)).unwrap();
    let flags = |section: Section| raw.sections[raw.position(section.id()).unwrap()].flags;
    assert_eq!(flags(Section::RegionNeighbours), 0);
    for section in [Section::NodeOwner, Section::PortalEdge, Section::PortalRef] {
        assert_eq!(flags(section), SECTION_IDENTITY, "{section:?}");
    }
    let plain_raw = format_3();
    // With the portal bounds; the search arcs leave the turns at stubs out.
    assert_eq!(raw.sections.len(), plain_raw.sections.len() + 5);
    for section in &plain_raw.sections {
        let same = &raw.sections[raw.position(section.id).unwrap()];
        if ![Section::RegionInfo.id(), Section::CchSearchArcs.id()].contains(&section.id) {
            assert_eq!(same.bytes, section.bytes, "section {}", section.id);
        }
    }
    let changed = with_region_of(monaco_seam(0), |neighbours| {
        neighbours[0].unmatched_count = 1
    });
    assert_eq!(
        open(&changed.encode()).unwrap().dataset_hash(),
        sides[0].dataset_hash()
    );
    // `verify` finds every portal edge and reference right.
    let dir = tempfile::tempdir().unwrap();
    for side in [0, 1] {
        let path = dir.path().join(format!("side-{side}.mrt"));
        std::fs::write(&path, monaco_seam(side)).unwrap();
        PackageFile::verify(&path).unwrap();
    }
    // A region is cut once; a virtual seam has two sides.
    assert!(region::virtual_seam(&sides[0], 0).is_err());
    assert!(region::virtual_seam(&plain, 2).is_err());
    // Routes and matrices are the plain package's: the stubs are real roads.
    let engines = [monaco().1.as_slice(), monaco_seam(0), monaco_seam(1)].map(|bytes| {
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()))
    });
    let points = points();
    let as_json = |result: &dyn erased::Json| {
        let mut value = result.json();
        zero_timings(&mut value);
        without_search_counts(&mut value);
        without_package_hashes(&mut value);
        value
    };
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for from in &points {
            for to in &points {
                let [a, b, c] = [0, 1, 2].map(|at| {
                    match engines[at].route(RouteRequest::new(*from, *to, profile)) {
                        Ok(route) => as_json(&route),
                        Err(failure) => {
                            let mut value = as_json(&*failure.diagnostics);
                            value["error"] = format!("{:?}", failure.error).into();
                            value
                        }
                    }
                });
                assert_same(&a, &b, &format!("side 0, {profile:?} {from:?} -> {to:?}"));
                assert_same(&a, &c, &format!("side 1, {profile:?} {from:?} -> {to:?}"));
            }
        }
    }
    let request: RouteMatrixRequest = serde_json::from_value(serde_json::json!({
        "sources": points.iter().map(|p| serde_json::json!({"lat": p.lat, "lng": p.lng})).collect::<Vec<_>>(),
        "targets": points.iter().map(|p| serde_json::json!({"lat": p.lat, "lng": p.lng})).collect::<Vec<_>>(),
        "profile": "wheeled",
    }))
    .unwrap();
    let [a, b] = [0, 1].map(|at| as_json(&engines[at].matrix(request.clone())));
    assert_same(&a, &b, "the wheeled matrix");
}

/// `package` (a region) with its neighbours changed by `edit`.
fn with_region_of(package: &[u8], edit: impl FnOnce(&mut Vec<RegionNeighbour>)) -> RawPackage {
    let mut raw = RawPackage::parse(package).unwrap();
    let at = raw.position(Section::RegionNeighbours.id()).unwrap();
    let mut neighbours = raw.sections[at]
        .bytes
        .as_chunks::<REGION_NEIGHBOUR_BYTES>()
        .0
        .iter()
        .map(|bytes| RegionNeighbour::from_bytes(bytes).unwrap())
        .collect::<Vec<_>>();
    edit(&mut neighbours);
    raw.sections[at].bytes = neighbours.iter().flat_map(|n| n.to_bytes()).collect();
    raw
}

/// Side 0 of Monaco's virtual seam with section `section`'s bytes changed
/// by `edit`.
fn with_seam_section(section: Section, edit: impl FnOnce(&mut Vec<u8>)) -> RawPackage {
    let mut raw = RawPackage::parse(monaco_seam(0)).unwrap();
    let at = raw.position(section.id()).unwrap();
    edit(&mut raw.sections[at].bytes);
    raw
}

fn edit_portal(bytes: &mut [u8], index: usize, edit: impl FnOnce(&mut PortalEdge)) {
    let at = index * PORTAL_EDGE_BYTES;
    let chunk: &mut [u8; PORTAL_EDGE_BYTES] =
        (&mut bytes[at..at + PORTAL_EDGE_BYTES]).try_into().unwrap();
    let mut portal = PortalEdge::from_bytes(chunk);
    edit(&mut portal);
    *chunk = portal.to_bytes();
}

fn edit_ref(bytes: &mut [u8], index: usize, edit: impl FnOnce(&mut PortalRef)) {
    let at = index * PORTAL_REF_BYTES;
    let chunk: &mut [u8; PORTAL_REF_BYTES] =
        (&mut bytes[at..at + PORTAL_REF_BYTES]).try_into().unwrap();
    let mut reference = PortalRef::from_bytes(chunk);
    edit(&mut reference);
    *chunk = reference.to_bytes();
}

fn verify_error(raw: &RawPackage) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("routing.mrt");
    std::fs::write(&path, raw.encode()).unwrap();
    match PackageFile::verify(&path) {
        Ok(_) => panic!("the package verified"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn region_sections_are_checked() {
    let node_count = open(&monaco().1).unwrap().counts().node_count;
    let count = open(monaco_seam(0)).unwrap().view().portal_edge_count();
    // The stub bits cover the nodes, and no more.
    let raw = with_seam_section(Section::NodeOwner, |bytes| bytes.truncate(bytes.len() - 8));
    assert!(open_error(&raw).contains("stub nodes"));
    if !node_count.is_multiple_of(64) {
        let raw = with_seam_section(Section::NodeOwner, |bytes| {
            let last = bytes.len() - 1;
            bytes[last] |= 0x80;
        });
        assert!(open_error(&raw).contains("stub nodes"));
    }
    // Portal edges, references and neighbours come together, with stubs.
    for section in [
        Section::PortalEdge,
        Section::PortalRef,
        Section::RegionNeighbours,
    ] {
        let mut raw = RawPackage::parse(monaco_seam(0)).unwrap();
        let at = raw.position(section.id()).unwrap();
        raw.sections.remove(at);
        assert!(open_error(&raw).contains("portal sections"), "{section:?}");
    }
    // A reference per portal edge.
    let raw = with_seam_section(Section::PortalRef, |bytes| {
        bytes.truncate(bytes.len() - PORTAL_REF_BYTES)
    });
    assert!(open_error(&raw).contains("portal references"));
    // Portal edges: sorted, distinct, in range, a known neighbour, known
    // flags, and the direction their flag says between an owned node and a
    // stub.
    type Edit = fn(&mut Vec<u8>);
    let cases: [Edit; 6] = [
        |bytes| {
            let second: [u8; PORTAL_EDGE_BYTES] = bytes[PORTAL_EDGE_BYTES..2 * PORTAL_EDGE_BYTES]
                .try_into()
                .unwrap();
            bytes[..PORTAL_EDGE_BYTES].copy_from_slice(&second);
        },
        |bytes| edit_portal(bytes, 0, |portal| portal.edge = u32::MAX),
        |bytes| edit_portal(bytes, 0, |portal| portal.neighbour = 1),
        |bytes| edit_portal(bytes, 0, |portal| portal.flags |= 1 << 3),
        |bytes| edit_portal(bytes, 0, |portal| portal.flags ^= PORTAL_ENTERING),
        |bytes| edit_portal(bytes, 0, |portal| portal.edge -= 1),
    ];
    assert!(count >= 2);
    for (case, edit) in cases.into_iter().enumerate() {
        let error = open_error(&with_seam_section(Section::PortalEdge, edit));
        assert!(error.contains("portal edges"), "case {case}: {error}");
    }
    // Each neighbour counts its portals; reserved bytes are zero; at least
    // one neighbour.
    let error = open_error(&with_region_of(monaco_seam(0), |n| n[0].portal_count += 1));
    assert!(error.contains("neighbours"), "{error}");
    let error = open_error(&with_region_of(monaco_seam(0), |n| {
        n[0].unmatched_count = n[0].portal_count + 1
    }));
    assert!(error.contains("neighbours"), "{error}");
    let raw = with_seam_section(Section::RegionNeighbours, |bytes| bytes[63] = 1);
    assert!(open_error(&raw).contains("neighbours"));
    let raw = with_seam_section(Section::RegionNeighbours, |bytes| bytes.clear());
    assert!(open_error(&raw).contains("neighbours"));
    // Element sizes and flags are the section's.
    let mut raw = RawPackage::parse(monaco_seam(0)).unwrap();
    let at = raw.position(Section::NodeOwner.id()).unwrap();
    raw.sections[at].flags = SECTION_REQUIRED | SECTION_IDENTITY;
    assert!(open_error(&raw).contains("wrong element size, flags"));
    // `verify`: every edge between an owned node and a stub is a portal
    // edge, and each reference names its edge.
    let raw = with_seam_section(Section::PortalRef, |bytes| {
        edit_ref(bytes, 0, |r| r.way_id += 1)
    });
    assert!(open(&raw.encode()).is_ok());
    assert!(verify_error(&raw).contains("reference does not name it"));
    let mut raw = RawPackage::parse(monaco_seam(0)).unwrap();
    for (section, bytes) in [
        (Section::PortalEdge, PORTAL_EDGE_BYTES),
        (Section::PortalRef, PORTAL_REF_BYTES),
    ] {
        let at = raw.position(section.id()).unwrap();
        raw.sections[at].bytes.drain(..bytes);
    }
    // Their size follows from the portals.
    raw.sections
        .retain(|section| section.id != Section::PortalBound.id());
    let raw = {
        let mut raw = raw;
        let at = raw.position(Section::RegionNeighbours.id()).unwrap();
        let mut neighbour =
            RegionNeighbour::from_bytes(raw.sections[at].bytes.as_slice().try_into().unwrap())
                .unwrap();
        neighbour.portal_count -= 1;
        raw.sections[at].bytes = neighbour.to_bytes().to_vec();
        raw
    };
    assert!(open(&raw.encode()).is_ok());
    assert!(verify_error(&raw).contains("is not a portal edge"));
}

/// Monaco compiled as the containers west and east of 7.42° E (band 300 m,
/// halo 800 m), both from the whole extract, and their GeoJSON borders.
fn monaco_containers() -> &'static ([Vec<u8>; 2], [wayfarer_compiler::CompileResult; 2]) {
    static CONTAINERS: OnceLock<([Vec<u8>; 2], [wayfarer_compiler::CompileResult; 2])> =
        OnceLock::new();
    CONTAINERS.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let results = [0, 1].map(|side| {
            let output = dir.path().join(format!("container-{side}.mrt"));
            let request =
                CompileRequest::new(&pbf, &output).container(monaco_container(dir.path(), side));
            compile(&request, &CancelToken::new(), |_| {}).unwrap()
        });
        let bytes = [0, 1]
            .map(|side| std::fs::read(dir.path().join(format!("container-{side}.mrt"))).unwrap());
        (bytes, results)
    })
}

const CONTAINER_IDS: [&str; 2] = [
    "01000000000000000000000000000000",
    "02000000000000000000000000000000",
];

/// Side `side` of Monaco's container pair, its border written to `dir`.
fn monaco_container(dir: &Path, side: usize) -> wayfarer_compiler::ContainerSpec {
    let ring = if side == 0 {
        serde_json::json!([
            [0.0, 40.0],
            [7.42, 40.0],
            [7.42, 47.0],
            [0.0, 47.0],
            [0.0, 40.0]
        ])
    } else {
        serde_json::json!([
            [7.42, 40.0],
            [10.0, 40.0],
            [10.0, 47.0],
            [7.42, 47.0],
            [7.42, 40.0]
        ])
    };
    let boundary = dir.join(format!("border-{side}.geojson"));
    let feature = serde_json::json!({
        "type": "Feature", "properties": {},
        "geometry": {"type": "Polygon", "coordinates": [ring]},
    });
    std::fs::write(&boundary, feature.to_string()).unwrap();
    let mut spec = wayfarer_compiler::ContainerSpec::new(
        boundary,
        CONTAINER_IDS[side],
        CONTAINER_IDS[1 - side],
    );
    spec.band_m = Some(300);
    spec.halo_m = 800;
    spec
}

#[test]
fn a_container_compile_cuts_the_band_where_both_sides_agree() {
    let (bytes, results) = monaco_containers();
    let plain = open(&monaco().1).unwrap();
    let sides = [0, 1].map(|side| open(&bytes[side]).unwrap());
    let views = [sides[0].view(), sides[1].view()];
    let node_count = plain.counts().node_count;
    assert_eq!(sides[0].counts().node_count, node_count);
    // Every node is owned by exactly one side, and deep nodes by their own.
    let mut owned = [0usize; 2];
    let osm = |view: &wayfarer_package::format::Sections<'_>, node: u32| view.osm_node_id(node);
    let by_osm: std::collections::HashMap<i64, u32> = (0..node_count as u32)
        .filter_map(|node| osm(&views[1], node).map(|id| (id, node)))
        .collect();
    for node in 0..node_count as u32 {
        let stub = views[0].is_stub(node);
        owned[usize::from(stub)] += 1;
        let (lat, lng) = views[0].node_lat_lng(node);
        let metres_east = (lng - 7.42) * 111_320.0 * wayfarer_package::math::cos(lat.to_radians());
        if metres_east < -310.0 {
            assert!(!stub, "node {node} is deep west");
        } else if metres_east > 310.0 {
            assert!(stub, "node {node} is deep east");
        }
        if let Some(other) = osm(&views[0], node).and_then(|id| by_osm.get(&id)) {
            assert_ne!(views[1].is_stub(*other), stub, "node {node}");
        }
    }
    assert!(owned[0] > 0 && owned[1] > 0);
    // The reports, the region info and the neighbours.
    for side in [0, 1] {
        let report = results[side].report.container.as_ref().unwrap();
        let view = &views[side];
        let stubs = (0..node_count as u32).filter(|n| view.is_stub(*n)).count();
        assert_eq!(report.stub_node_count, stubs);
        assert_eq!(report.owned_node_count, node_count - stubs);
        assert_eq!(
            report.portal_edges_entering + report.portal_edges_leaving,
            view.portal_edge_count()
        );
        assert!(report.band_node_count > 0 && report.cut_pair_count > 0);
        assert_eq!(
            (
                report.frozen_unresolved_count,
                report.unmatched_portal_count
            ),
            (0, 0)
        );
        let region = sides[side].region_info().unwrap();
        assert_eq!(region.flags, REGION_HAS_NODE_OWNER);
        assert_eq!(
            (region.cut_rule, region.cut_param, region.halo_m),
            (cut_rule::BANDED_MIN_CUT, 300, 800)
        );
        assert_eq!(region.region_id[0], side as u8 + 1);
        let neighbours = sides[side].region_neighbours().unwrap();
        assert_eq!(neighbours.len(), 1);
        assert_eq!(neighbours[0].region_id[0], 2 - side as u8);
        assert_eq!(results[side].dataset_hash, sides[side].dataset_hash());
    }
    assert_ne!(
        sides[0].region_info().unwrap().boundary_hash,
        sides[1].region_info().unwrap().boundary_hash
    );
    // Both list the same portal edges, entering one and leaving the other.
    let found = region::match_portals(&views[0], &views[1]);
    assert!(found.matched > 0);
    assert_eq!(
        (found.same_direction, found.only_first, found.only_second),
        (0, 0, 0),
        "{found:?}"
    );
    // The whole extract is there, so routes are the plain package's.
    let engines = [monaco().1.as_slice(), &bytes[0], &bytes[1]].map(|bytes| {
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()))
    });
    let points = points();
    for from in &points {
        for to in &points {
            let [a, b, c] = [0, 1, 2].map(|at| {
                let route = engines[at]
                    .route(RouteRequest::new(*from, *to, MobilityProfile::Wheeled))
                    .map(|route| {
                        let mut value = erased::Json::json(&route);
                        zero_timings(&mut value);
                        without_search_counts(&mut value);
                        without_package_hashes(&mut value);
                        value
                    });
                route.map_err(|failure| format!("{:?}", failure.error))
            });
            assert_eq!(a, b, "west {from:?} -> {to:?}");
            assert_eq!(a, c, "east {from:?} -> {to:?}");
        }
    }
}

#[test]
fn a_container_compile_keeps_a_frozen_cut_and_checks_its_request() {
    let (bytes, _) = monaco_containers();
    let dir = tempfile::tempdir().unwrap();
    let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    // East again, keeping west's cut: the same package and no unmatched
    // portal, the neighbour named by its dataset hash.
    let west = dir.path().join("west.mrt");
    std::fs::write(&west, &bytes[0]).unwrap();
    let mut spec = monaco_container(dir.path(), 1);
    spec.frozen_cut = Some(west.clone());
    let output = dir.path().join("east.mrt");
    let result = compile(
        &CompileRequest::new(&pbf, &output).container(spec.clone()),
        &CancelToken::new(),
        |_| {},
    )
    .unwrap();
    let report = result.report.container.unwrap();
    assert_eq!(
        (
            report.cut_pair_count,
            report.frozen_unresolved_count,
            report.unmatched_portal_count
        ),
        (0, 0, 0)
    );
    let east = PackageFile::open(&output).unwrap();
    let fresh = open(&bytes[1]).unwrap();
    assert_eq!(east.dataset_hash(), fresh.dataset_hash());
    let neighbour = east.region_neighbours().unwrap()[0];
    assert_ne!(neighbour.identity_hash, [0; 32]);
    let found = region::match_portals(&east.view(), &open(&bytes[0]).unwrap().view());
    assert_eq!(
        (found.same_direction, found.only_first, found.only_second),
        (0, 0, 0)
    );
    // Requests that can't be compiled fail before the compile starts.
    let invalid = |edit: &dyn Fn(&mut wayfarer_compiler::ContainerSpec)| {
        let mut spec = monaco_container(dir.path(), 0);
        edit(&mut spec);
        let request = CompileRequest::new(&pbf, dir.path().join("bad.mrt")).container(spec);
        match compile(&request, &CancelToken::new(), |_| {}) {
            Err(error) => {
                assert_eq!(error.code(), "invalid_request", "{error}");
                error.to_string()
            }
            Ok(_) => panic!("compiled"),
        }
    };
    assert!(invalid(&|spec| spec.region_id = Some("xyz".into())).contains("regionId"));
    assert!(invalid(&|spec| spec.neighbour_id = spec.region_id.clone()).contains("same id"));
    assert!(invalid(&|spec| spec.halo_m = spec.band_m.unwrap()).contains("halo"));
    assert!(invalid(&|spec| spec.band_m = Some(0)).contains("band"));
    assert!(
        invalid(&|spec| spec.boundary = Some(dir.path().join("none.geojson"))).contains("boundary")
    );
    std::fs::write(
        dir.path().join("point.geojson"),
        r#"{"type": "Point", "coordinates": [7.4, 43.7]}"#,
    )
    .unwrap();
    assert!(
        invalid(&|spec| spec.boundary = Some(dir.path().join("point.geojson")))
            .contains("boundary")
    );
    let mut request = CompileRequest::new(&pbf, dir.path().join("v2.mrt"))
        .container(monaco_container(dir.path(), 0));
    request.package_format = PackageFormat::V2;
    assert_eq!(
        compile(&request, &CancelToken::new(), |_| {})
            .unwrap_err()
            .code(),
        "invalid_request"
    );
    assert!(!dir.path().join("bad.mrt").exists());
    // A cut that doesn't separate the sides fails the compile and leaves
    // nothing behind: the plain package has no portal edges.
    let plain = dir.path().join("plain.mrt");
    std::fs::write(&plain, &monaco().1).unwrap();
    let mut spec = monaco_container(dir.path(), 1);
    spec.frozen_cut = Some(plain);
    let output = dir.path().join("unseparated.mrt");
    let error = compile(
        &CompileRequest::new(&pbf, &output).container(spec),
        &CancelToken::new(),
        |_| {},
    )
    .unwrap_err();
    assert!(error.to_string().contains("separate"), "{error}");
    assert!(!output.exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains("unseparated"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn portal_bounds_make_an_overlay_that_bounds_routes_across_containers() {
    use wayfarer_package::bundle::{Manifest, Overlay};
    let (bytes, results) = monaco_containers();
    let plain = open(&monaco().1).unwrap();
    let sides = [0, 1].map(|side| open(&bytes[side]).unwrap());
    let views = [sides[0].view(), sides[1].view()];
    // Every stored column has bounds, entering × leaving each.
    for side in [0, 1] {
        let view = &views[side];
        assert_eq!(view.portal_bound_columns, view.cch_search_columns);
        assert_eq!(
            view.portal_bound_columns.count_ones(),
            2,
            "a container stores every column"
        );
        assert_eq!(
            results[side]
                .report
                .container
                .as_ref()
                .unwrap()
                .portal_bound_columns,
            view.portal_bound_columns
        );
        let (entering, leaving) = view.portal_sides();
        for column in 0..2 {
            let bounds = view.portal_bounds(column).unwrap();
            assert_eq!(bounds.len(), entering.len() * leaving.len());
            assert!(bounds.iter().any(|bound| bound.is_finite()));
        }
    }
    // The overlay of the two matches every leaving portal edge, and its
    // distances are the plain package's (both containers hold the whole
    // extract), never more.
    let column = 0;
    assert!(plain.view().stored_search_arcs(column).is_some());
    let (overlay, found) = Overlay::new(&views, column).unwrap();
    let leaving: usize = views.iter().map(|view| view.portal_sides().1.len()).sum();
    assert_eq!((found.matched, found.unmatched), (leaving, 0));
    let plain_view = plain.view();
    let plain_node = |id: i64| plain_view.nodes_with_osm_id(id).first().copied();
    let owned = |side: usize| -> Vec<(u32, u32)> {
        let view = &views[side];
        (0..view.node_count as u32)
            .filter(|node| !view.is_stub(*node))
            .filter_map(|node| Some((node, plain_node(view.osm_node_id(node)?)?)))
            .step_by(97)
            .collect()
    };
    let nodes = [owned(0), owned(1)];
    let (mut compared, mut finite, mut equal, mut crossing) = (0, 0, 0, 0);
    for from_side in [0, 1] {
        for to_side in [0, 1] {
            let sources: Vec<u32> = nodes[from_side].iter().map(|(_, p)| *p).collect();
            let targets: Vec<u32> = nodes[to_side].iter().map(|(_, p)| *p).collect();
            let expected = region::cch_distances(&plain_view, column, &sources, &targets).unwrap();
            for (i, (from, _)) in nodes[from_side].iter().enumerate() {
                for (j, (to, _)) in nodes[to_side].iter().enumerate() {
                    let want = expected[i * targets.len() + j];
                    let got = overlay.distance(from_side, *from, to_side, *to);
                    if want.is_finite() {
                        // Less on a path over the halo, where the turns at
                        // the stubs count nothing.
                        let slack = 1e-4 * want.max(1.0);
                        assert!(
                            got <= want + slack,
                            "{from_side}:{from} -> {to_side}:{to}: overlay {got}, plain {want}"
                        );
                        equal += usize::from(got >= want - slack);
                    } else {
                        assert!(got.is_infinite());
                    }
                    compared += 1;
                    finite += usize::from(want.is_finite());
                    crossing += usize::from(from_side != to_side && want.is_finite());
                }
            }
        }
    }
    assert!(compared > 100 && crossing > 50, "{compared} {crossing}");
    assert!(equal * 3 >= finite * 2, "{equal} of {finite} equal");
    // The manifest names both regions and the overlay's columns.
    let manifest = Manifest::new(&[
        ("west.mrt".into(), &sides[0]),
        ("east.mrt".into(), &sides[1]),
    ])
    .unwrap();
    assert_eq!(manifest.regions.len(), 2);
    assert_eq!(manifest.regions[0].region_id, CONTAINER_IDS[0]);
    assert_eq!(manifest.regions[0].neighbours, [CONTAINER_IDS[1]]);
    assert_eq!(manifest.regions[1].dataset_hash, sides[1].dataset_hash());
    assert_eq!(manifest.overlay.len(), 2);
    assert_eq!(manifest.overlay[0].portals.unmatched, 0);
    assert!(
        Manifest::new(&[
            ("west.mrt".into(), &sides[0]),
            ("again.mrt".into(), &sides[0])
        ])
        .is_err()
    );
    assert!(Manifest::new(&[("plain.mrt".into(), &plain)]).is_err());
    // Bounds are derived: not in the identity. A wrong length, a negative
    // bound, or bounds without portals don't open.
    let without = {
        let mut raw = RawPackage::parse(&bytes[0]).unwrap();
        raw.sections
            .retain(|section| section.id != Section::PortalBound.id());
        raw
    };
    assert_eq!(
        open(&without.encode()).unwrap().dataset_hash(),
        sides[0].dataset_hash()
    );
    let edit = |change: &dyn Fn(&mut RawSection)| {
        let mut raw = RawPackage::parse(&bytes[0]).unwrap();
        let at = raw.position(Section::PortalBound.id()).unwrap();
        change(&mut raw.sections[at]);
        open_error(&raw)
    };
    assert!(edit(&|s| s.bytes.truncate(s.bytes.len() - 4)).contains("portal bounds"));
    assert!(
        edit(&|s| s.bytes[..4].copy_from_slice(&(-1.0f32).to_le_bytes())).contains("portal bounds")
    );
    assert!(edit(&|s| s.param = turn_floor_param(0b100)).contains("portal bounds"));
    // The bounds are flat: no slopes above the turn floors.
    assert!(edit(&|s| s.param |= 1 << 24).contains("wrong element size, flags or parameter"));
    let mut bare = format_3();
    let at = RawPackage::parse(&bytes[0]).unwrap();
    let bound_section = at.sections[at.position(Section::PortalBound.id()).unwrap()].clone();
    let insert_at = bare
        .sections
        .iter()
        .position(|s| s.id > bound_section.id)
        .unwrap_or(bare.sections.len());
    bare.sections.insert(insert_at, bound_section);
    assert!(
        open_error(&bare).contains("portal bounds"),
        "{}",
        open_error(&bare)
    );
}

/// Routes `cases` random pairs of points (wheeled and on foot alternately)
/// in `bundle` and in `plain`, snapped on `plain` and translated onto the
/// containers, and checks they agree: the same cost, distance and duration,
/// the same cost with the search from the destinations started early, no
/// unmatched crossing or unresolved replay, and every edge in its source's
/// container. Returns the routes found, those that crossed containers and
/// those that took the same edges.
#[cfg(feature = "experimental-regions")]
/// `bundle.snap` reads only the containers `containers_near` finds and
/// gives what snapping in every container gives, at points near and between
/// `plain`'s nodes (offset up to about 3 km), for several radii and both
/// profiles. Returns the containers read and the containers there were,
/// summed over the snaps at the default radius.
#[cfg(feature = "experimental-regions")]
fn bundle_snap_selection(
    bundle: &wayfarer::regions::Bundle,
    plain: &RoutingPackage,
) -> (usize, usize) {
    use wayfarer::SnapRequest;
    let view = plain.file().view();
    let mut seed = 5u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as u32
    };
    let (mut read, mut total) = (0, 0);
    for case in 0..120 {
        let (lat, lng) = view.node_lat_lng(next() % view.node_count as u32);
        let offset = |value: u32| (f64::from(value % 2001) - 1000.0) * 3e-5;
        let point = GeoPoint::new(lat + offset(next()), lng + offset(next()));
        let profile = if case % 2 == 0 {
            MobilityProfile::Wheeled
        } else {
            MobilityProfile::OnFoot
        };
        for radius in [None, Some(10), Some(400), Some(2_500), Some(50_000)] {
            let mut request = SnapRequest::new(point, profile);
            request.max_distance_m = radius;
            let everywhere = bundle.snap_in(0..bundle.region_count(), &request);
            assert_eq!(bundle.snap(&request), everywhere, "{point:?} {radius:?}");
            let near = bundle.containers_near(point, radius.unwrap_or(75));
            assert!(near.windows(2).all(|pair| pair[0] < pair[1]));
            assert!(
                everywhere.iter().all(|found| near.contains(&found.region)),
                "{point:?} {radius:?}: {near:?}"
            );
            if radius.is_none() {
                read += near.len();
                total += bundle.region_count();
            }
        }
    }
    // Far from every container, none is read.
    let (lat, lng) = view.node_lat_lng(0);
    assert!(
        bundle
            .containers_near(GeoPoint::new(lat + 1.0, lng), 10_000)
            .is_empty()
    );
    (read, total)
}

fn bundle_route_parity(
    bundle: &wayfarer::regions::Bundle,
    plain: &Arc<RoutingPackage>,
    cases: usize,
) -> (usize, usize, usize) {
    use wayfarer::SnapRequest;
    use wayfarer::regions::{BundlePath, package_route};
    let engine = RoutingEngine::from_package(plain.clone());
    let view = plain.file().view();
    let point = |node: u32| {
        let (lat, lng) = view.node_lat_lng(node);
        GeoPoint::new(lat, lng)
    };
    let mut seed = 11u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as u32
    };
    let (mut routed, mut crossing, mut same_edges) = (0, 0, 0);
    for case in 0..cases {
        let profile = if case % 2 == 0 {
            MobilityProfile::Wheeled
        } else {
            MobilityProfile::OnFoot
        };
        let node_count = view.node_count as u32;
        let (from, to) = (point(next() % node_count), point(next() % node_count));
        let snap = |point: GeoPoint| engine.snap(SnapRequest::new(point, profile)).candidates;
        let (origins, destinations) = (snap(from), snap(to));
        if origins.is_empty() || destinations.is_empty() {
            continue;
        }
        let translate = |locations: &[wayfarer::CorrelatedLocation]| {
            locations
                .iter()
                .map(|location| {
                    // The same edge in a container: same shape, in the same
                    // direction (a closed way's two directions share ends).
                    let found = bundle.translate(plain, location).expect("a container edge");
                    let there = bundle.package(found.region).file().view();
                    let (mut want, mut got) = (Vec::new(), Vec::new());
                    view.edge_shape(view.edge_for_id(location.edge_id).unwrap(), &mut want);
                    there.edge_shape(there.edge_for_id(found.location.edge_id).unwrap(), &mut got);
                    assert_eq!(want, got);
                    found
                })
                .collect::<Vec<_>>()
        };
        let expected = package_route(plain, profile, &origins, &destinations).unwrap();
        let (bundle_origins, bundle_destinations) = (translate(&origins), translate(&destinations));
        let found = bundle
            .route(profile, &bundle_origins, &bundle_destinations)
            .unwrap();
        // The same with the search from the destinations at once, and soon.
        let costs = |path: Option<BundlePath>| path.map(|path| path.total_cost);
        for alone in [0, 5] {
            wayfarer::internals::set_forward_alone(Some(alone));
            let both = [
                package_route(plain, profile, &origins, &destinations).unwrap(),
                bundle
                    .route(profile, &bundle_origins, &bundle_destinations)
                    .unwrap(),
            ];
            wayfarer::internals::set_forward_alone(None);
            for (path, want) in both.into_iter().zip([&expected, &found]) {
                let (got, want) = (costs(path), costs(want.clone()));
                assert!(
                    match (got, want) {
                        (Some(got), Some(want)) => (got - want).abs() <= 1e-6 * want.max(1.0),
                        (got, want) => got == want,
                    },
                    "case {case}, {alone} edges alone: {got:?}, {want:?}"
                );
            }
        }
        match (&expected, &found) {
            (None, None) => {}
            (Some(expected), Some(found)) => {
                routed += 1;
                let window = 1e-6 * expected.total_cost.max(1.0);
                assert!(
                    (expected.total_cost - found.total_cost).abs() <= window,
                    "case {case}: {} in the bundle, {} in the package",
                    found.total_cost,
                    expected.total_cost
                );
                assert!((expected.distance_m - found.distance_m).abs() <= 1e-3);
                assert!((expected.duration_s - found.duration_s).abs() <= 1e-3);
                same_edges += usize::from(expected.edge_refs == found.edge_refs);
                crossing += usize::from(found.portal_crossings > 0);
                let stats = found.bundle.as_ref().unwrap();
                assert_eq!(stats.unmatched_crossing_count, 0);
                assert_eq!(stats.unresolved_replay_count, 0);
                for edge in &found.edges {
                    let view = bundle.package(usize::from(edge.region)).file().view();
                    let source = view.edge_source(edge.edge as usize);
                    assert!(!view.is_stub(source), "an edge in its source's container");
                }
            }
            _ => panic!("case {case}: {expected:?} in the package, {found:?} in the bundle"),
        }
        // Between routes each pooled state keeps at most its budget.
        let memory = bundle.memory();
        assert!(memory.pooled_states >= 1);
        assert!(
            memory.state_bytes <= memory.pooled_states * bundle.kept_state_bytes(),
            "case {case}: {memory:?}"
        );
    }
    (routed, crossing, same_edges)
}

/// Monaco cut by a container map into several containers, each compiled
/// from the whole extract by the map: every node is owned by exactly one,
/// some have several neighbours, every portal edge matches, and the bundle
/// routes as the plain package.
#[cfg(feature = "experimental-regions")]
#[test]
fn a_container_map_cuts_a_package_into_containers_that_route_as_it() {
    use wayfarer::regions::Bundle;
    use wayfarer_package::container_map::{ContainerMap, partition};

    let plain_file = open(&monaco().1).unwrap();
    let plain_view = plain_file.view();
    let edges = plain_view.edge_count as u64;
    let (map, report) = partition(&plain_file, edges / 5).unwrap();
    assert!(
        map.containers.len() >= 4,
        "{} containers",
        map.containers.len()
    );
    assert_eq!(
        map.containers.iter().map(|c| c.node_count).sum::<u64>(),
        plain_view.node_count as u64
    );
    assert!(map.containers.iter().all(|c| c.edge_count * 4 >= edges / 5));
    assert!(map.containers.iter().any(|c| c.neighbours.len() >= 2));
    assert_eq!(report.cut_without_osm_node, 0);
    assert!(report.cut_pairs > 0);
    assert_eq!(ContainerMap::from_json(&map.to_json()).unwrap(), map);
    // The same package cuts the same map.
    assert_eq!(partition(&plain_file, edges / 5).unwrap().0, map);

    let dir = tempfile::tempdir().unwrap();
    let map_path = dir.path().join("monaco.map.json");
    std::fs::write(&map_path, map.to_json()).unwrap();
    let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    let mut containers = Vec::new();
    for (index, entry) in map.containers.iter().enumerate() {
        let output = dir.path().join(format!("container-{index}.mrt"));
        let request = CompileRequest::new(&pbf, &output).country("MC").container(
            wayfarer_compiler::ContainerSpec::from_map(&map_path, index as u32),
        );
        let result = compile(&request, &CancelToken::new(), |_| {}).unwrap();
        let cut = result.report.container.as_ref().unwrap();
        assert_eq!(
            cut.owned_node_count as u64, entry.node_count,
            "container {index}"
        );
        assert_eq!(
            cut.neighbour_count,
            entry.neighbours.len(),
            "container {index}"
        );
        assert_eq!(cut.nearest_node_count, 0);
        let file = PackageFile::open(&output).unwrap();
        let info = file.region_info().unwrap();
        assert_eq!(
            info.cut_rule,
            wayfarer_package::format::cut_rule::CONTAINER_MAP
        );
        assert_eq!(info.cut_param, index as u32);
        assert_eq!(info.boundary_hash, map.hash());
        containers.push(Arc::new(RoutingPackage::open(&output).unwrap()));
    }
    let bundle = Bundle::new(containers).unwrap();
    for summary in bundle.summary() {
        assert_eq!(summary.matched_leaving, summary.portal_edges_leaving);
    }
    let plain = Arc::new(RoutingPackage::from_bytes(&monaco().1).unwrap());
    // The overlay's landmarks, chosen before the routes: the parity holds
    // with the overlay guided by them.
    assert!(bundle.prepare_overlay(MobilityProfile::Wheeled).unwrap() >= 0.0);
    assert!(bundle.memory().landmark_bytes > 0);
    assert_eq!(
        bundle.prepare_overlay(MobilityProfile::Wheeled).unwrap(),
        0.0
    );
    let (routed, crossing, same_edges) = bundle_route_parity(&bundle, &plain, 120);
    assert!(routed >= 60, "{routed} routes");
    assert!(crossing >= 20, "{crossing} routes crossed containers");
    assert!(
        same_edges * 10 >= routed * 8,
        "{same_edges} of {routed} took the same edges"
    );

    // Requests that mix the two rules, or name no container of the map,
    // fail before the compile starts.
    let invalid = |spec: wayfarer_compiler::ContainerSpec| {
        let request = CompileRequest::new(&pbf, dir.path().join("bad.mrt")).container(spec);
        match compile(&request, &CancelToken::new(), |_| {}) {
            Err(error) => {
                assert_eq!(error.code(), "invalid_request", "{error}");
                error.to_string()
            }
            Ok(_) => panic!("compiled"),
        }
    };
    let count = map.containers.len() as u32;
    assert!(
        invalid(wayfarer_compiler::ContainerSpec::from_map(&map_path, count))
            .contains("not container")
    );
    let mut mixed = wayfarer_compiler::ContainerSpec::from_map(&map_path, 0);
    mixed.band_m = Some(300);
    assert!(invalid(mixed).contains("only map"));
    let mut no_index = wayfarer_compiler::ContainerSpec::from_map(&map_path, 0);
    no_index.container = None;
    assert!(invalid(no_index).contains("index"));
}

/// Monaco compiled as a whole bundle from its container map: the extract is
/// split by the containers' footprints, every container compiles from its
/// own input, each owns exactly its nodes, and the bundle opened from the
/// manifest routes as the plain package.
#[cfg(feature = "experimental-regions")]
#[test]
fn a_bundle_compiles_from_one_extract_and_routes_as_the_package() {
    use wayfarer::ValidationMode;
    use wayfarer::regions::{Bundle, BundleValidation};
    use wayfarer_compiler::bundle_compile::{BundleCompile, compile_bundle, predicted_peak_bytes};
    use wayfarer_package::container_map::partition;

    let plain_file = open(&monaco().1).unwrap();
    let edges = plain_file.view().edge_count as u64;
    let (map, _) = partition(&plain_file, edges / 5).unwrap();
    assert!((0..map.containers.len() as u32).all(|c| !map.container_cells(c).is_empty()));
    let dir = tempfile::tempdir().unwrap();
    let map_path = dir.path().join("monaco.map.json");
    std::fs::write(&map_path, map.to_json()).unwrap();
    let job = BundleCompile {
        input: Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf"),
        map: map_path,
        out_dir: dir.path().join("bundle"),
        halo_m: 500,
        threads: 2,
        memory_budget: 1 << 30,
        country: Some("MC".into()),
        keep_inputs: true,
        split_inputs: None,
        roads: None,
    };
    let report = compile_bundle(&job, &CancelToken::new(), &|_| {}).unwrap();
    assert_eq!(report.containers.len(), map.containers.len());
    for ((built, entry), input) in report
        .containers
        .iter()
        .zip(&map.containers)
        .zip(&report.split.containers)
    {
        assert_eq!(built.owned_node_count as u64, entry.node_count);
        assert_eq!(built.neighbour_count, entry.neighbours.len());
        // Each compile is predicted from the input it reads.
        assert_eq!(built.input_bytes, input.byte_len);
        assert_eq!(
            built.predicted_peak_bytes,
            predicted_peak_bytes(input.byte_len)
        );
    }
    // Monaco is small for a 500 m halo, but some inputs hold less than the
    // whole extract.
    assert!(
        report
            .split
            .containers
            .iter()
            .any(|input| input.way_count < report.split.way_count)
    );
    let bundle = Bundle::open(&report.manifest).unwrap();
    for summary in bundle.summary() {
        assert_eq!(summary.matched_leaving, summary.portal_edges_leaving);
        assert_eq!(summary.validation, ValidationMode::Full);
    }
    let plain = Arc::new(RoutingPackage::from_bytes(&monaco().1).unwrap());
    let (routed, crossing, same_edges) = bundle_route_parity(&bundle, &plain, 80);
    assert!(routed >= 40, "{routed} routes");
    assert!(crossing >= 10, "{crossing} routes crossed containers");
    assert!(
        same_edges * 10 >= routed * 8,
        "{same_edges} of {routed} took the same edges"
    );
    // Monaco's containers fit the default budget: the route memory stays.
    assert!(bundle.memory().state_bytes > 0);
    drop(bundle);

    // Verified once, the bundle opens trusted; a token that doesn't match
    // its file opens that package with every check.
    let verified = Bundle::verify(&report.manifest).unwrap();
    assert_eq!(verified.regions.len(), map.containers.len());
    let mut tokens = verified.trust_tokens();
    assert_eq!(tokens.len(), map.containers.len());
    let trusted =
        Bundle::open_with(&report.manifest, &BundleValidation::Trusted(tokens.clone())).unwrap();
    assert!(
        trusted
            .summary()
            .iter()
            .all(|summary| summary.validation == ValidationMode::Trusted)
    );
    drop(trusted);
    let first = tokens.keys().next().unwrap().clone();
    tokens.insert(first, "wft1:not-a-token".into());
    let mixed = Bundle::open_with(&report.manifest, &BundleValidation::Trusted(tokens)).unwrap();
    let summary = mixed.summary();
    assert_eq!(summary[0].validation, ValidationMode::Full);
    assert!(
        summary[1..]
            .iter()
            .all(|summary| summary.validation == ValidationMode::Trusted)
    );
    // With no memory kept between routes, routes don't change and nothing
    // stays behind.
    mixed.set_kept_state_bytes(0);
    let (again, _, _) = bundle_route_parity(&mixed, &plain, 80);
    assert_eq!(again, routed);
    let memory = mixed.memory();
    assert_eq!((memory.state_bytes, memory.containers_held), (0, 0));
    drop(mixed);
    stored_landmarks_route_the_same(&report.manifest, &plain);
    stored_portals_route_the_same(&report.manifest, &plain, &verified.trust_tokens());
    routes_start_together_on_a_new_bundle(&report.manifest, &verified.trust_tokens());
    a_damaged_container_fails_its_routes(&report.manifest, &verified.trust_tokens());
}

/// Landmarks stored once are read by later opens, which route the same; a
/// file that is damaged, or of another bundle, is passed over.
#[cfg(feature = "experimental-regions")]
fn stored_landmarks_route_the_same(manifest: &Path, plain: &Arc<RoutingPackage>) {
    use wayfarer::regions::Bundle;

    let profiles = [MobilityProfile::Wheeled, MobilityProfile::OnFoot];
    let measured = Bundle::open(manifest).unwrap();
    let expected = bundle_route_parity(&measured, plain, 80);
    let paths = profiles.map(|profile| measured.store_landmarks(profile).unwrap());
    let stored = paths.each_ref().map(|path| std::fs::read(path).unwrap());
    let bytes = measured.memory().landmark_bytes;
    assert!(bytes > 0 && paths[0] != paths[1]);

    let read = Bundle::open(manifest).unwrap();
    assert_eq!(read.memory().landmark_bytes, 0);
    assert_eq!(bundle_route_parity(&read, plain, 80), expected);
    assert_eq!(read.memory().landmark_bytes, bytes);
    // Measured or read, the landmarks are the same bytes, and so again when
    // the file there is another column's or cut short.
    std::fs::write(&paths[0], &stored[1]).unwrap();
    std::fs::write(&paths[1], &stored[1][..stored[1].len() / 2]).unwrap();
    let again = Bundle::open(manifest).unwrap();
    assert_eq!(bundle_route_parity(&again, plain, 80), expected);
    for ((profile, path), bytes) in profiles.iter().zip(&paths).zip(&stored) {
        for bundle in [&read, &again] {
            assert_eq!(&bundle.store_landmarks(*profile).unwrap(), path);
            assert_eq!(&std::fs::read(path).unwrap(), bytes);
        }
    }
    // Without a manifest there is nowhere to store them.
    let packages = (0..read.region_count())
        .map(|region| read.package(region).clone())
        .collect();
    let bundle = Bundle::new(packages).unwrap();
    assert!(bundle.store_landmarks(MobilityProfile::Wheeled).is_err());
}

/// Portals stored once are the ones a route finds itself, and a bundle that
/// reads them routes the same, as does one whose file is damaged.
#[cfg(feature = "experimental-regions")]
fn stored_portals_route_the_same(
    manifest: &Path,
    plain: &Arc<RoutingPackage>,
    tokens: &std::collections::BTreeMap<String, String>,
) {
    use wayfarer::regions::{Bundle, BundleValidation};

    let trusted = BundleValidation::Trusted(tokens.clone());
    let without = Bundle::open_with(manifest, &trusted).unwrap();
    let expected = bundle_route_parity(&without, plain, 80);
    let path = without.store_portals().unwrap();
    let stored = std::fs::read(&path).unwrap();

    // Read, routed on twice (the second finds everything in memory) and
    // written again: the same file.
    let read = Bundle::open_with(manifest, &trusted).unwrap();
    for _ in 0..2 {
        assert_eq!(bundle_route_parity(&read, plain, 80), expected);
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(read.store_portals().unwrap(), path);
    assert_eq!(std::fs::read(&path).unwrap(), stored);

    let mut damaged = stored.clone();
    damaged[stored.len() / 2] ^= 1;
    for bytes in [&damaged[..], &stored[..stored.len() / 2]] {
        std::fs::write(&path, bytes).unwrap();
        let bundle = Bundle::open_with(manifest, &trusted).unwrap();
        assert_eq!(bundle_route_parity(&bundle, plain, 80), expected);
    }
    // Without a manifest there is nowhere to store them.
    let packages = (0..read.region_count())
        .map(|region| read.package(region).clone())
        .collect();
    assert!(Bundle::new(packages).unwrap().store_portals().is_err());
}

/// The first routes on a trusted bundle, all at once: on the threads of one
/// rayon pool, where a thread that waits for a route's parallel work picks
/// up the next route, and on a [`wayfarer::QueryPool`]. Each gets the route
/// it gets alone, and none waits for ever.
#[cfg(feature = "experimental-regions")]
fn routes_start_together_on_a_new_bundle(
    manifest: &Path,
    tokens: &std::collections::BTreeMap<String, String>,
) {
    use rayon::prelude::*;
    use wayfarer::regions::{Bundle, BundleValidation};
    use wayfarer::{QueryPool, QueryPoolOptions, SnapRequest};

    let profile = MobilityProfile::Wheeled;
    let trusted = BundleValidation::Trusted(tokens.clone());
    let route = |bundle: &Bundle, (from, to): (GeoPoint, GeoPoint)| {
        let snap = |point| bundle.snap(&SnapRequest::new(point, profile));
        let found = bundle.route(profile, &snap(from), &snap(to)).unwrap();
        found.map(|path| (path.cost.to_bits(), path.edges))
    };
    let points = points();
    let pairs = (0..64)
        .map(|at| {
            let (from, to) = (at % points.len(), (at * 7 + 3) % points.len());
            (points[from], points[to])
        })
        .collect::<Vec<_>>();
    let alone = Bundle::open_with(manifest, &trusted).unwrap();
    let expected = pairs
        .iter()
        .map(|pair| route(&alone, *pair))
        .collect::<Vec<_>>();
    assert!(expected.iter().flatten().count() > 16);

    let shared = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    // Room for every route, however few cores there are.
    let options = QueryPoolOptions::default().with_max_waiting(pairs.len());
    let queries = QueryPool::new(options).unwrap();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        // Dropped when an assertion fails, so that the watch below ends too
        // and the failure is reported.
        let done = done;
        scope.spawn(move || {
            // A deadlock can't be unwound: the test run ends here.
            let waited = finished.recv_timeout(std::time::Duration::from_secs(120));
            if waited == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                eprintln!("routes that start together wait for ever");
                std::process::abort();
            }
        });
        for _ in 0..8 {
            let bundle = Bundle::open_with(manifest, &trusted).unwrap();
            let found = shared.install(|| {
                pairs
                    .par_iter()
                    .with_max_len(1)
                    .map(|pair| route(&bundle, *pair))
                    .collect::<Vec<_>>()
            });
            assert_eq!(found, expected);
        }
        let bundle = Bundle::open_with(manifest, &trusted).unwrap();
        let found = std::thread::scope(|callers| {
            let running = pairs
                .iter()
                .map(|pair| {
                    callers.spawn(|| queries.run(|| route(&bundle, *pair)).expect("room to wait"))
                })
                .collect::<Vec<_>>();
            running
                .into_iter()
                .map(|caller| caller.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(found, expected);
        done.send(()).unwrap();
    });
}

/// A trusted bundle open leaves each package's checks to the first route
/// that reaches it: with every container's cell tree zeroed behind the
/// token's back (same length and modification time), the bundle opens, and
/// a route fails with the check's error rather than running.
#[cfg(feature = "experimental-regions")]
fn a_damaged_container_fails_its_routes(
    manifest: &Path,
    tokens: &std::collections::BTreeMap<String, String>,
) {
    use wayfarer::SnapRequest;
    use wayfarer::regions::{Bundle, BundleError, BundleValidation};

    let trusted = BundleValidation::Trusted(tokens.clone());
    let points = points();
    let ends = {
        let bundle = Bundle::open_with(manifest, &trusted).unwrap();
        let snap =
            |point: GeoPoint| bundle.snap(&SnapRequest::new(point, MobilityProfile::Wheeled));
        let ends = [snap(points[0]), snap(points[1])];
        let route = bundle.route(MobilityProfile::Wheeled, &ends[0], &ends[1]);
        assert!(route.unwrap().is_some());
        ends
    };
    let mut path = manifest.to_path_buf();
    for name in tokens.keys() {
        path = manifest.parent().unwrap().join(name);
        let mut bytes = std::fs::read(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let raw = RawPackage::parse(&bytes).unwrap();
        let at = section_offset(&raw, &bytes, Section::CchCellTree);
        let len = raw.sections[raw.position(Section::CchCellTree.id()).unwrap()]
            .bytes
            .len();
        bytes[at..at + len].fill(0);
        std::fs::write(&path, &bytes).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
    }
    let bundle = Bundle::open_with(manifest, &trusted).unwrap();
    for _ in 0..2 {
        let error = bundle
            .route(MobilityProfile::Wheeled, &ends[0], &ends[1])
            .unwrap_err();
        assert!(matches!(&error, BundleError::Package(_)), "{error}");
        assert!(error.to_string().contains("cell tree"), "{error}");
    }
    // One package: the deferred open leaves the check, `open_with` runs it.
    let name = path.file_name().unwrap().to_str().unwrap();
    let token = PackageValidation::Trusted(tokens[name].clone());
    let package = PackageFile::open_deferred(&path, &token).unwrap();
    assert_eq!(package.validation(), ValidationMode::Trusted);
    assert!(package.check_deferred().is_err());
    assert!(PackageFile::open_with(&path, &token).is_err());
    let full = PackageFile::open_deferred(&path, &PackageValidation::Full);
    assert!(full.is_err());
}

/// Rebuilding a bundle in place: a cancel after some containers compiled,
/// or a container that fails, leaves the bundle already there whole (its
/// manifest opens, its packages unchanged, no staging left); a rebuild that
/// completes replaces it.
#[cfg(feature = "experimental-regions")]
#[test]
fn a_cancelled_or_failed_bundle_rebuild_leaves_the_old_bundle_whole() {
    use wayfarer::regions::Bundle;
    use wayfarer_compiler::CompileError;
    use wayfarer_compiler::bundle_compile::{BundleCompile, compile_bundle};
    use wayfarer_package::container_map::partition;

    let plain_file = open(&monaco().1).unwrap();
    let edges = plain_file.view().edge_count as u64;
    let (map, _) = partition(&plain_file, edges / 4).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let map_path = dir.path().join("monaco.map.json");
    std::fs::write(&map_path, map.to_json()).unwrap();
    let out_dir = dir.path().join("bundle");
    let mut job = BundleCompile {
        input: Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf"),
        map: map_path,
        out_dir: out_dir.clone(),
        halo_m: 500,
        threads: 2,
        memory_budget: 1 << 30,
        country: Some("MC".into()),
        keep_inputs: true,
        split_inputs: None,
        roads: None,
    };
    let first = compile_bundle(&job, &CancelToken::new(), &|_| {}).unwrap();
    let packages = |report: &wayfarer_compiler::bundle_compile::BundleCompileReport| {
        report
            .containers
            .iter()
            .map(|container| std::fs::read(&container.package).unwrap())
            .collect::<Vec<_>>()
    };
    let before = packages(&first);
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(&out_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let listed = names();
    let unchanged = || {
        Bundle::open(&first.manifest).unwrap();
        assert_eq!(packages(&first), before);
        assert_eq!(names(), listed);
    };

    // A smaller halo changes every package. Cancelled once one compiled.
    job.halo_m = 200;
    let cancel = CancelToken::new();
    let on_event = |event: &str| {
        if event.starts_with("container ") && event.contains(" compiled in ") {
            cancel.cancel();
        }
    };
    assert!(matches!(
        compile_bundle(&job, &cancel, &on_event),
        Err(CompileError::Cancelled)
    ));
    unchanged();

    // A container whose input is not an extract fails the compile, the
    // others compiled.
    let inputs = dir.path().join("inputs");
    std::fs::create_dir(&inputs).unwrap();
    for at in 0..map.containers.len() {
        let name = format!("c{at}.osm.pbf");
        std::fs::copy(out_dir.join("inputs").join(&name), inputs.join(&name)).unwrap();
    }
    std::fs::write(inputs.join("c0.osm.pbf"), b"not an extract").unwrap();
    job.split_inputs = Some(inputs);
    assert!(matches!(
        compile_bundle(&job, &CancelToken::new(), &|_| {}),
        Err(CompileError::Failed(_))
    ));
    unchanged();

    job.split_inputs = None;
    let rebuilt = compile_bundle(&job, &CancelToken::new(), &|_| {}).unwrap();
    assert_ne!(packages(&rebuilt), before);
    Bundle::open(&rebuilt.manifest).unwrap();
    assert_eq!(names(), listed);
}

/// Monaco's extract cut into containers without compiling it, through the
/// parts path a continent takes (a coarse first cut, min-cut refined), then
/// compiled as a bundle: every container owns exactly its nodes and the
/// bundle routes as the plain package.
#[cfg(feature = "experimental-regions")]
#[test]
fn a_bundle_compiles_from_an_extract_cut_into_parts_and_routes_as_the_package() {
    use wayfarer::regions::Bundle;
    use wayfarer_compiler::bundle_compile::{BundleCompile, compile_bundle};
    use wayfarer_compiler::partition_pbf::{PbfPartitionOptions, partition_pbf};

    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    let dir = tempfile::tempdir().unwrap();
    let mut options = PbfPartitionOptions::new(u64::MAX);
    options.threads = 2;
    options.temp_dir = dir.path().to_path_buf();
    options.coarse_cell_e7 = 5_000;
    // Containers of about an eighth of the skeleton's edges (two per pair).
    let (_, skeleton) = partition_pbf(&input, &options, &CancelToken::new(), &|_| {}).unwrap();
    let edges = 2 * skeleton.skeleton_pair_count as u64;
    options.container_edges = edges / 8;
    let (whole, whole_report) =
        partition_pbf(&input, &options, &CancelToken::new(), &|_| {}).unwrap();
    assert_eq!(whole_report.part_count, 1);
    options.part_edges = edges / 2;
    let (map, report) = partition_pbf(&input, &options, &CancelToken::new(), &|_| {}).unwrap();
    assert!(report.part_count >= 2, "{} parts", report.part_count);
    assert_eq!(
        partition_pbf(&input, &options, &CancelToken::new(), &|_| {})
            .unwrap()
            .0,
        map
    );
    let total = |map: &wayfarer_package::container_map::ContainerMap| {
        map.containers.iter().map(|c| c.node_count).sum::<u64>()
    };
    assert_eq!(total(&map), total(&whole));
    assert_eq!(map.dataset_hash, whole.dataset_hash);
    assert!(
        map.containers.len() >= 4,
        "{} containers",
        map.containers.len()
    );
    let map_path = dir.path().join("monaco.map.json");
    std::fs::write(&map_path, map.to_json()).unwrap();
    let job = BundleCompile {
        input,
        map: map_path,
        out_dir: dir.path().join("bundle"),
        halo_m: 500,
        threads: 2,
        memory_budget: 1 << 30,
        country: Some("MC".into()),
        keep_inputs: false,
        split_inputs: None,
        roads: None,
    };
    let built = compile_bundle(&job, &CancelToken::new(), &|_| {}).unwrap();
    assert_eq!(built.containers.len(), map.containers.len());
    assert!(built.containers.iter().all(|c| c.owned_node_count > 0));
    let bundle = Bundle::open(&built.manifest).unwrap();
    for summary in bundle.summary() {
        assert_eq!(summary.matched_leaving, summary.portal_edges_leaving);
    }
    let plain = Arc::new(RoutingPackage::from_bytes(&monaco().1).unwrap());
    let (routed, crossing, _) = bundle_route_parity(&bundle, &plain, 80);
    assert!(routed >= 40, "{routed} routes");
    assert!(crossing >= 10, "{crossing} routes crossed containers");
    // Containers clipped to their halos: a snap skips most of them.
    let (read, total) = bundle_snap_selection(&bundle, &plain);
    assert!(read * 2 < total, "read {read} of {total} containers");
}

/// Monaco's container pair opened as a bundle routes as the plain package:
/// the same costs and edges (by OSM reference) on random pairs of points
/// for wheeled and on foot, some crossing between the containers, by the
/// two-directional search and by the forward one. Both
/// containers hold the whole extract, so every route is in both; the
/// Poland gate checks containers clipped to their halos.
#[cfg(feature = "experimental-regions")]
#[test]
fn a_bundle_routes_across_containers_as_the_plain_package() {
    use wayfarer::SnapRequest;
    use wayfarer::regions::{Bundle, BundleError};
    use wayfarer_package::bundle::Manifest;

    let (bytes, _) = monaco_containers();
    let containers = bytes
        .each_ref()
        .map(|bytes| Arc::new(RoutingPackage::from_bytes(bytes).unwrap()));
    let bundle = Bundle::new(containers.to_vec()).unwrap();
    for (region, summary) in bundle.summary().iter().enumerate() {
        assert_eq!(summary.region_id, CONTAINER_IDS[region]);
        assert_eq!(summary.matched_leaving, summary.portal_edges_leaving);
        assert!(summary.owned_node_count < summary.node_count);
    }
    let plain = Arc::new(RoutingPackage::from_bytes(&monaco().1).unwrap());
    let (routed, crossing, same_edges) = bundle_route_parity(&bundle, &plain, 120);
    let view = plain.file().view();
    let point = |node: u32| {
        let (lat, lng) = view.node_lat_lng(node);
        GeoPoint::new(lat, lng)
    };
    assert!(routed >= 60, "{routed} routes");
    assert!(
        crossing >= 10,
        "{crossing} routes crossed between the containers"
    );
    // The rest are ties at the same cost: the search breaks them by edge
    // ids, which differ between the packages.
    assert!(
        same_edges * 10 >= routed * 8,
        "{same_edges} of {routed} took the same edges"
    );

    // Both containers hold the whole extract, so a snap reads both.
    bundle_snap_selection(&bundle, &plain);

    // Snapping in the bundle keeps owned edges only, and routes.
    let points = (point(0), point(view.node_count as u32 / 2));
    let snapped = |point: GeoPoint| bundle.snap(&SnapRequest::new(point, MobilityProfile::Wheeled));
    let (origins, destinations) = (snapped(points.0), snapped(points.1));
    assert!(!origins.is_empty() && !destinations.is_empty());
    // Snapping in some containers keeps theirs.
    let request = SnapRequest::new(points.0, MobilityProfile::Wheeled);
    for region in [0, 1] {
        let some = bundle.snap_in([region, 7], &request);
        let want = origins
            .iter()
            .filter(|found| found.region == region)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(some, want);
    }
    assert!(
        bundle
            .route(MobilityProfile::Wheeled, &origins, &destinations)
            .unwrap()
            .is_some()
    );

    // Opened from a manifest; a changed package or a plain one is refused.
    let dir = tempfile::tempdir().unwrap();
    let mut regions = Vec::new();
    for side in [0, 1] {
        let name = format!("container-{side}.mrt");
        std::fs::write(dir.path().join(&name), &bytes[side]).unwrap();
        regions.push((name, open(&bytes[side]).unwrap()));
    }
    let entries = regions
        .iter()
        .map(|(name, file)| (name.clone(), file))
        .collect::<Vec<_>>();
    let manifest = Manifest::new(&entries).unwrap();
    let path = dir.path().join("manifest.json");
    std::fs::write(&path, serde_json::to_string(&manifest).unwrap()).unwrap();
    let opened = Bundle::open(&path).unwrap();
    assert_eq!(opened.region_count(), 2);
    // Windows refuses to overwrite a file while a mapping of it is open.
    drop(opened);
    std::fs::write(dir.path().join("container-1.mrt"), &monaco().1).unwrap();
    assert!(matches!(
        Bundle::open(&path),
        Err(BundleError::Manifest(_) | BundleError::Package(_))
    ));
    assert!(matches!(
        Bundle::new(vec![plain.clone()]),
        Err(BundleError::NotABundle(_))
    ));
    assert!(matches!(
        Bundle::new(vec![containers[0].clone(), containers[0].clone()]),
        Err(BundleError::NotABundle(_))
    ));
}

/// The route's cost explained edge by edge adds up to what the search paid.
fn explained(route: &wayfarer::RouteResult) {
    let explained = route.cost_summary.total_cost;
    assert!(
        (explained - route.cost).abs() <= 1e-3 * route.cost,
        "{explained} explained of {}",
        route.cost
    );
}

/// On a package with elevation the bicycle and the truck read grades: on
/// a plane rising northward, a ride north takes longer than on the same
/// roads without heights and a ride south less; `useHills` prices climbs
/// beyond their time; a grade limit closes steep climbs; and the hill
/// options are refused on a package without elevation.
#[test]
fn bicycles_and_trucks_read_grades_where_the_package_has_elevation() {
    use wayfarer::RouteError;
    let groups = AttributeGroups::BICYCLE
        .union(AttributeGroups::TRUCK)
        .union(AttributeGroups::ELEVATION);
    let (hilly, _) = monaco_on_rising_terrain(groups);
    let engine = |bytes: &[u8]| {
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()))
    };
    let (hilly, flat) = (engine(&hilly), engine(monaco_with_attributes()));
    assert!(hilly.package().has_elevation() && !flat.package().has_elevation());
    let points = points();
    // 2.1 km apart, the second 130 m higher.
    let (south, north) = (points[1], points[4]);
    let request = |profile, from, to| RouteRequest::new(from, to, profile);
    let route = |engine: &RoutingEngine, request: RouteRequest| {
        engine
            .route(request)
            .unwrap_or_else(|failure| panic!("{:?}", failure.error))
    };

    let up = |profile| request(profile, south, north);
    let down = |profile| request(profile, north, south);
    let bicycle = MobilityProfile::Bicycle;
    let (climb, descent_route) = (route(&hilly, up(bicycle)), route(&hilly, down(bicycle)));
    let (flat_up, flat_down) = (route(&flat, up(bicycle)), route(&flat, down(bicycle)));
    assert!(
        climb.duration_s > 1.3 * flat_up.duration_s,
        "{} {}",
        climb.duration_s,
        flat_up.duration_s
    );
    assert!(
        descent_route.duration_s < flat_down.duration_s,
        "{} {}",
        descent_route.duration_s,
        flat_down.duration_s
    );
    let truck = MobilityProfile::Truck;
    assert!(route(&hilly, up(truck)).duration_s >= route(&flat, up(truck)).duration_s);

    // Total climb and descent: about the 130 m between the ends, per leg
    // and over the route; none without elevation.
    let (ascent, descent) = climb.elevation.map(|e| (e.ascent_m, e.descent_m)).unwrap();
    assert!(
        ascent - descent > 100.0 && ascent - descent < 160.0,
        "{ascent} {descent}"
    );
    explained(&climb);
    explained(&descent_route);
    let back = descent_route.elevation.unwrap();
    assert!(back.descent_m - back.ascent_m > 100.0, "{back:?}");
    let wayfarer::RouteSegment::Routed(leg) = &climb.segments[0] else {
        panic!("a routed leg")
    };
    assert_eq!(leg.elevation, climb.elevation);
    assert_eq!(flat_up.elevation, None);

    // Hill aversion: a climb costs more than its time below `useHills` 1.
    let with_hills = |use_hills| {
        let mut request = up(bicycle);
        request.options.costing.bicycle.use_hills = use_hills;
        route(&hilly, request).cost
    };
    let (averse, default, keen) = (with_hills(0.0), with_hills(0.5), with_hills(1.0));
    assert!(
        averse > default && default > keen,
        "{averse} {default} {keen}"
    );

    // A generous limit changes nothing; a 2 % one closes the climbs (a
    // bicycle's limit binds uphill only).
    let limited = |pct, request: RouteRequest| {
        let mut request = request;
        request.options.costing.bicycle.max_grade_pct = Some(pct);
        request.options.costing.truck.max_grade_pct = Some(pct);
        hilly.route(request)
    };
    assert_eq!(limited(50.0, up(bicycle)).unwrap().cost, climb.cost);
    match limited(2.0, up(bicycle)) {
        Err(_) => {}
        Ok(result) => assert!(result.cost > climb.cost, "{}", result.cost),
    }
    match limited(2.0, up(truck)) {
        Err(_) => {}
        Ok(result) => assert!(result.cost > route(&hilly, up(truck)).cost),
    }

    // Without elevation, hill options are refused rather than ignored.
    let mut request = up(bicycle);
    request.options.costing.bicycle.use_hills = 0.0;
    let error = flat.route(request).unwrap_err().error;
    assert!(
        matches!(error, RouteError::InvalidRequest { reason } if reason.contains("elevation")),
        "{error:?}"
    );
    let mut request = up(truck);
    request.options.costing.truck.max_grade_pct = Some(8.0);
    assert!(flat.route(request).is_err());
}

/// On a package with elevation walkers read slopes: on a plane rising
/// northward, a walk north takes longer than the walk back over the same
/// ways, both take at least their flat time, matrices and isochrones agree
/// with routes, and the network export gives the times routes use. Vehicles
/// without a hill model are unchanged.
#[test]
fn walkers_read_slopes_where_the_package_has_elevation() {
    let engine = |bytes: &[u8]| {
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()))
    };
    let (hilly, flat) = (engine(&monaco_with_elevation().0), engine(&monaco().1));
    assert!(hilly.package().has_elevation() && !flat.package().has_elevation());
    let points = points();
    // 2.1 km apart, the second 130 m higher.
    let (south, north) = (points[1], points[4]);
    let route = |engine: &RoutingEngine, from, to, profile| {
        engine
            .route(RouteRequest::new(from, to, profile))
            .unwrap_or_else(|failure| panic!("{:?}", failure.error))
    };
    for profile in [MobilityProfile::OnFoot, MobilityProfile::Legged] {
        let (up, down) = (
            route(&hilly, south, north, profile),
            route(&hilly, north, south, profile),
        );
        let flat_up = route(&flat, south, north, profile);
        assert!(
            up.duration_s > 1.03 * down.duration_s,
            "{} s up, {} s down",
            up.duration_s,
            down.duration_s
        );
        assert!(
            up.duration_s > 1.03 * flat_up.duration_s,
            "{} s up, {} s flat",
            up.duration_s,
            flat_up.duration_s
        );
        assert!(up.elevation.unwrap().ascent_m > 100.0);
        explained(&up);
        explained(&down);
        let recost = up.recosts.iter().find(|recost| recost.profile == profile);
        let recost = recost.and_then(|recost| recost.duration_s).unwrap();
        assert!(
            (recost - up.duration_s).abs() <= 1e-3 * up.duration_s,
            "recosted {recost} s, routed {} s",
            up.duration_s
        );

        let mut request = RouteMatrixRequest::new(points.clone(), points.clone(), profile);
        request.options.max_correlation_distance_m = RouteRequest::new(south, north, profile)
            .options
            .max_correlation_distance_m;
        let hills = hilly.matrix(request.clone());
        let mut compared = 0;
        for (cell, flat) in hills.cells.iter().zip(&flat.matrix(request).cells) {
            let (Some(cost), Some(flat_cost)) = (cell.cost, flat.cost) else {
                assert_eq!(cell.cost.is_some(), flat.cost.is_some());
                continue;
            };
            // Between the same two edges a slope only adds. (The search may
            // end on another of a point's snap candidates, whose distance
            // from the point it prices but does not report.)
            if cell.edge_ids.first() == flat.edge_ids.first()
                && cell.edge_ids.last() == flat.edge_ids.last()
            {
                assert!(cost >= flat_cost - 1e-3, "{cost}, {flat_cost} flat");
                compared += 1;
            }
            if cell.source_index != cell.target_index {
                let (from, to) = (points[cell.source_index], points[cell.target_index]);
                let route = route(&hilly, from, to, profile);
                assert!(
                    (route.cost - cost).abs() <= 1e-3 * cost.max(1.0),
                    "route {}, cell {cost}",
                    route.cost
                );
            }
        }
        assert!(compared > 20, "{compared}");
    }
    let wheeled = |engine| route(engine, south, north, MobilityProfile::Wheeled);
    assert_eq!(wheeled(&hilly).cost, wheeled(&flat).cost);

    // The export: the ids are the same in both packages.
    let request =
        wayfarer::network::NetworkExportRequest::new().with_profile(MobilityProfile::OnFoot);
    let edges = |engine: &RoutingEngine| {
        engine
            .network_edges(&request)
            .unwrap()
            .map(|edge| {
                // Steps are climbing already, and a ferry does not climb.
                let flat = edge.ferry || edge.highway.as_deref() == Some("steps");
                let climb = edge.elevation.filter(|_| !flat);
                (edge.edge_id, (edge.profiles[0].duration_s, climb))
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let (on_hills, on_flat) = (edges(&hilly), edges(&flat));
    let mut slower = 0;
    for (id, (duration, elevation)) in &on_hills {
        let (Some(duration), Some(flat)) = (duration, on_flat[id].0) else {
            assert_eq!(duration.is_some(), on_flat[id].0.is_some());
            continue;
        };
        assert!(*duration >= flat, "edge {id}: {duration} s, {flat} s flat");
        if elevation.is_some_and(|elevation| elevation.grade_pct > 4.0) {
            assert!(*duration > flat, "edge {id} climbs for nothing");
            slower += 1;
        }
    }
    assert!(slower > 100, "{slower}");
    // A route's time is that of its edges.
    let walked = route(&hilly, south, north, MobilityProfile::OnFoot);
    let wayfarer::RouteSegment::Routed(leg) = &walked.segments[0] else {
        panic!("a routed leg")
    };
    let inner = &leg.edge_ids[1..leg.edge_ids.len() - 1];
    let exported = inner.iter().filter_map(|id| on_hills[id].0).sum::<f64>();
    assert!(
        exported < walked.duration_s && exported > 0.9 * walked.duration_s,
        "{exported} s over the inner edges of {} s",
        walked.duration_s
    );
}

/// A bundle of containers with elevation walks as the plain package with
/// elevation does: the flat portal bounds and stored metric still bound the
/// slope-aware costs.
#[cfg(feature = "experimental-regions")]
#[test]
fn a_bundle_with_elevation_walks_as_the_plain_package() {
    let dir = tempfile::tempdir().unwrap();
    let terrain = dir.path().join("monaco.wtr");
    std::fs::write(&terrain, rising_terrain().write()).unwrap();
    let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
    let containers = [0, 1].map(|side| {
        let output = dir.path().join(format!("container-{side}.mrt"));
        let request = CompileRequest::new(&pbf, &output)
            .attribute_groups(AttributeGroups::ELEVATION)
            .terrain(&terrain)
            .container(monaco_container(dir.path(), side));
        compile(&request, &CancelToken::new(), |_| {}).unwrap();
        let bytes = std::fs::read(&output).unwrap();
        Arc::new(RoutingPackage::from_bytes(&bytes).unwrap())
    });
    let bundle = wayfarer::regions::Bundle::new(containers.to_vec()).unwrap();
    let plain = Arc::new(RoutingPackage::from_bytes(&monaco_with_elevation().0).unwrap());
    let (routed, crossing, _) = bundle_route_parity(&bundle, &plain, 120);
    assert!(routed >= 60, "{routed} routes");
    assert!(crossing >= 15, "{crossing} routes crossed containers");
}

/// The stored turn metrics' sections.
const STORED_TURNS: [Section; 5] = [
    Section::TurnRank,
    Section::TurnParent,
    Section::TurnArcFirst,
    Section::TurnArcHead,
    Section::TurnArcWeight,
];

/// Monaco in format 3 with the turn metrics of driving and walking, once.
fn monaco_with_turns() -> &'static [u8] {
    static PACKAGE: OnceLock<Vec<u8>> = OnceLock::new();
    PACKAGE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let output = dir.path().join("monaco-turns.mrt");
        let request = CompileRequest::new(&pbf, &output)
            .country("MC")
            .stored_turn_metrics(StoredTurnMetrics(vec![
                MobilityProfile::Wheeled,
                MobilityProfile::OnFoot,
            ]));
        let result = compile(&request, &CancelToken::new(), |_| {}).unwrap();
        let bytes = std::fs::read(&output).unwrap();
        let report = result.report;
        assert_eq!(report.byte_len, bytes.len());
        assert_eq!(
            report.stored_turn_metrics_byte_len,
            bytes.len() - monaco().1.len()
        );
        RoutingPackage::verify(&output).unwrap();
        bytes
    })
}

fn verify_turns(raw: &RawPackage) -> Result<(), String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turns.mrt");
    std::fs::write(&path, raw.encode()).unwrap();
    RoutingPackage::verify(&path)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[test]
fn turn_metrics_are_appended_outside_the_identity() {
    let (plain, turns) = (&monaco().1, monaco_with_turns());
    let (without, with) = (open(plain).unwrap(), open(turns).unwrap());
    assert_eq!(without.dataset_hash(), with.dataset_hash());
    let (plain, raw) = (
        RawPackage::parse(plain).unwrap(),
        RawPackage::parse(turns).unwrap(),
    );
    // The other sections, byte for byte, then the five.
    assert_eq!(raw.sections.len(), plain.sections.len() + 5);
    for (a, b) in plain.sections.iter().zip(&raw.sections) {
        assert_eq!((a.id, a.param, &a.bytes), (b.id, b.param, &b.bytes));
    }
    for (entry, section) in raw.sections[plain.sections.len()..]
        .iter()
        .zip(STORED_TURNS)
    {
        assert_eq!((entry.id, entry.flags), (section.id(), 0));
    }
    // The file is the one a writer of every section writes.
    assert_eq!(raw.encode(), turns);
    // Once only.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("twice.mrt");
    std::fs::write(&path, turns).unwrap();
    let metrics = wayfarer_costing::turns::build_turn_metrics(
        &with.view(),
        &[wayfarer_costing::turns::StoredTurnMetric::of(
            MobilityProfile::Wheeled,
        )],
        &|| Ok(()),
    )
    .unwrap();
    assert!(PackageFile::append_turn_metrics(&path, &metrics).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), turns);
}

#[test]
fn stored_turn_metrics_route_as_built_ones_do() {
    let open = |bytes: &[u8]| Arc::new(RoutingPackage::from_bytes(bytes).unwrap());
    let (stored, built, plain) = (
        open(monaco_with_turns()),
        open(&monaco().1),
        open(&monaco().1),
    );
    let profiles = [MobilityProfile::Wheeled, MobilityProfile::OnFoot];
    built.prepare_turn_potentials(&profiles).unwrap();
    let engines = [&stored, &built, &plain].map(|p| RoutingEngine::from_package(p.clone()));
    let points = points();
    let as_json = |result: &dyn erased::Json| {
        let mut value = result.json();
        zero_timings(&mut value);
        value
    };
    for profile in profiles {
        for (from, to) in points
            .iter()
            .flat_map(|a| points.iter().map(move |b| (a, b)))
        {
            let route = |at: usize| engines[at].route(RouteRequest::new(*from, *to, profile));
            let what = format!("{profile:?} {from:?} -> {to:?}");
            match (route(0), route(1), route(2)) {
                (Ok(stored), Ok(built), Ok(plain)) => {
                    // The same search as on built metrics, label by label.
                    assert_same(&as_json(&stored), &as_json(&built), &what);
                    let (a, b) = (as_json(&stored), as_json(&plain));
                    assert_same(&a["route"], &b["route"], &what);
                }
                (Err(_), Err(_), Err(_)) => {}
                _ => panic!("{what}: one fails"),
            }
        }
    }
    for profile in ["wheeled", "on_foot"] {
        let places = points
            .iter()
            .cycle()
            .take(24)
            .map(|p| serde_json::json!({"lat": p.lat, "lng": p.lng}))
            .collect::<Vec<_>>();
        let [a, b] = [0, 1].map(|at| {
            let request: RouteMatrixRequest = serde_json::from_value(serde_json::json!({
                "sources": places, "targets": places, "profile": profile,
            }))
            .unwrap();
            as_json(&engines[at].matrix(request))
        });
        assert_same(&a, &b, &format!("the {profile} matrix"));
    }
    // Nothing was built.
    let stats = stored.prepare_turn_potentials(&[]).unwrap();
    assert_eq!((stats.metric_count, stats.arc_count), (2, 0));
    assert_eq!(stats.customize_ms, 0.0);
}

/// A package storing one profile's metric reads it, and builds the others when a host asks.
#[test]
fn missing_turn_metrics_are_built_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wheeled.mrt");
    std::fs::write(&path, &monaco().1).unwrap();
    let metrics = wayfarer_costing::turns::build_turn_metrics(
        &open(&monaco().1).unwrap().view(),
        &[wayfarer_costing::turns::StoredTurnMetric::of(
            MobilityProfile::Wheeled,
        )],
        &|| Ok(()),
    )
    .unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    let added = PackageFile::append_turn_metrics(&path, &metrics).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), len + added);
    RoutingPackage::verify(&path).unwrap();
    let package = RoutingPackage::open(&path).unwrap();
    let wheeled = package.prepare_turn_potentials(&[]).unwrap();
    assert_eq!((wheeled.metric_count, wheeled.arc_count), (1, 0));
    let all = package
        .prepare_turn_potentials(&[MobilityProfile::Wheeled, MobilityProfile::OnFoot])
        .unwrap();
    assert_eq!(all.metric_count, 4);
}

#[test]
fn stored_turn_metrics_are_checked() {
    let raw = || RawPackage::parse(monaco_with_turns()).unwrap();
    let edited = |section: Section, edit: &dyn Fn(&mut Vec<u8>)| {
        let mut raw = raw();
        let at = raw.position(section.id()).unwrap();
        edit(&mut raw.sections[at].bytes);
        raw
    };
    let set = |bytes: &mut [u8], index: usize, value: u32| {
        bytes[4 * index..4 * index + 4].copy_from_slice(&value.to_le_bytes());
    };
    verify_turns(&raw()).unwrap();
    // What a query relies on fails the open.
    let edges = open(monaco_with_turns()).unwrap().view().edge_count as u32;
    type Edit<'a> = &'a dyn Fn(&mut Vec<u8>);
    let malformed: [(Section, Edit<'_>); 10] = [
        (Section::TurnRank, &|bytes| set(bytes, 0, edges)),
        (Section::TurnRank, &|bytes| bytes.copy_within(0..4, 4)),
        (Section::TurnParent, &|bytes| set(bytes, 7, 7)),
        (Section::TurnParent, &|bytes| set(bytes, 7, edges)),
        (Section::TurnParent, &|bytes| {
            bytes.truncate(bytes.len() - 4)
        }),
        (Section::TurnArcFirst, &|bytes| set(bytes, 0, 1)),
        (Section::TurnArcFirst, &|bytes| set(bytes, 5, u32::MAX)),
        (Section::TurnArcHead, &|bytes| set(bytes, 0, edges)),
        (Section::TurnArcWeight, &|bytes| set_f32(bytes, 3, -1.0)),
        (Section::TurnArcWeight, &|bytes| set_f32(bytes, 3, f32::NAN)),
    ];
    for (index, (section, edit)) in malformed.into_iter().enumerate() {
        let error = open_error(&edited(section, edit));
        assert!(error.contains("turn metrics"), "{index}: {error}");
    }
    // The five come together, with one `param`.
    for section in STORED_TURNS {
        let mut raw = raw();
        raw.sections.retain(|entry| entry.id != section.id());
        open_error(&raw);
    }
    let mut other = raw();
    let at = other.position(Section::TurnArcHead.id()).unwrap();
    other.sections[at].param ^= 1;
    open_error(&other);
    // A weight that isn't the customized one opens, and fails the verify,
    // either way it is off and in either direction.
    let weights = open(monaco_with_turns()).unwrap().view().turns.weight.len();
    for index in [0, weights / 7, weights / 3, weights / 2, weights - 1] {
        for factor in [0.5, 2.0] {
            let raw = edited(Section::TurnArcWeight, &|bytes| {
                let at = 4 * index..4 * index + 4;
                let weight = f32::from_le_bytes(bytes[at].try_into().unwrap());
                set_f32(bytes, index, weight * factor + 1.0);
            });
            open(&raw.encode()).unwrap();
            let error = verify_turns(&raw).unwrap_err();
            assert!(error.contains("stored turn metric"), "{index}: {error}");
        }
    }
    // Another revision of the turn costs opens, and its metrics are left
    // alone.
    let mut other = raw();
    let at = other.position(Section::TurnRank.id()).unwrap();
    other.sections[at].param += 1;
    verify_turns(&other).unwrap();
    let package = RoutingPackage::from_bytes(&other.encode()).unwrap();
    let stats = package.prepare_turn_potentials(&[]).unwrap();
    assert_eq!(stats.metric_count, 0);
    assert!(stats.arc_count > 0);
}

/// Monaco with every field of an edge in an array of its own, as 0.8 wrote
/// it: `packed_edges` off.
fn monaco_with_edge_arrays() -> &'static [u8] {
    static PACKAGE: OnceLock<Vec<u8>> = OnceLock::new();
    PACKAGE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let pbf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/monaco.osm.pbf");
        let output = dir.path().join("monaco-arrays.mrt");
        let mut request = CompileRequest::new(&pbf, &output).country("MC");
        request.packed_edges = false;
        compile(&request, &CancelToken::new(), |_| {}).unwrap();
        std::fs::read(&output).unwrap()
    })
}

/// Packed edges (`docs/design/packed-edges.md`) hold what the arrays do, bit
/// for bit, and route the same; packages with the arrays still open.
#[test]
fn packed_edges_hold_and_route_as_the_arrays_do() {
    let [packed, arrays] = [monaco().1.as_slice(), monaco_with_edge_arrays()];
    let flags = |bytes: &[u8]| {
        u64::from_le_bytes(
            bytes[HEADER_V3_LAYOUT_FLAGS..HEADER_V3_LAYOUT_FLAGS + 8]
                .try_into()
                .unwrap(),
        )
    };
    assert_ne!(flags(packed) & u64::from(LAYOUT_PACKED_EDGES), 0);
    assert_eq!(flags(arrays) & u64::from(LAYOUT_PACKED_EDGES), 0);
    assert!(packed.len() < arrays.len() * 9 / 10);

    let [raw_packed, raw_arrays] = [packed, arrays].map(|bytes| RawPackage::parse(bytes).unwrap());
    for section in [
        Section::EdgeTarget,
        Section::EdgeTwin,
        Section::EdgeAccess,
        Section::EdgeFlags,
        Section::EdgeRoadRank,
        Section::EdgeJunction,
        Section::EdgeInferredSpeed,
        Section::EdgeDuration,
    ] {
        assert!(raw_packed.position(section.id()).is_none(), "{section:?}");
        assert!(raw_arrays.position(section.id()).is_some(), "{section:?}");
    }

    let files = [packed, arrays].map(|bytes| open(bytes).unwrap());
    let [a, b] = [files[0].view(), files[1].view()];
    assert_eq!((a.node_count, a.edge_count), (b.node_count, b.edge_count));
    for edge in 0..a.edge_count {
        let fields = |view: &wayfarer_package::format::Sections<'_>| {
            (
                view.edge_target(edge),
                view.edge_twin(edge),
                view.edge_access(edge).profiles(),
                view.edge_access(edge).sar(),
                view.edge_flags(edge),
                view.edge_road_rank(edge),
                view.junction(edge),
                view.edge_inferred_speed(edge),
                (view.edge_source(edge), view.edge_ends(edge)),
                view.heading_end(edge),
            )
        };
        assert_eq!(fields(&a), fields(&b), "edge {edge}");
        for column in 0..2 {
            assert_eq!(
                a.edge_durations(column).get(edge).to_bits(),
                b.edge_durations(column).get(edge).to_bits(),
                "edge {edge} column {column}"
            );
        }
    }

    let engines = [packed, arrays].map(|bytes| {
        RoutingEngine::from_package(Arc::new(RoutingPackage::from_bytes(bytes).unwrap()))
    });
    let points = points();
    for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
        for from in &points {
            for to in &points {
                let request = RouteRequest::new(*from, *to, profile);
                let [a, b] = engines
                    .each_ref()
                    .map(|engine| without_timings(format!("{:?}", engine.route(request.clone()))));
                assert_eq!(a, b, "{profile:?} {from:?} to {to:?}");
            }
        }
    }
}

/// Damage to the packed sections is refused, as damage to the arrays is.
#[test]
fn packed_edges_are_checked() {
    let with = |section: Section, edit: &dyn Fn(&mut Vec<u8>)| {
        let mut raw = format_3();
        let at = raw.position(section.id()).unwrap();
        edit(&mut raw.sections[at].bytes);
        open_error(&raw)
    };
    let missing = |section: Section| {
        let mut raw = format_3();
        let at = raw.position(section.id()).unwrap();
        raw.sections.remove(at);
        open_error(&raw)
    };
    for section in [
        Section::EdgeBlocks,
        Section::EdgeClassFields,
        Section::EdgeClassPace,
        Section::LoneInTarget,
    ] {
        missing(section);
        // One element short.
        with(section, &|bytes| {
            bytes.truncate(bytes.len() - section.element_bytes());
        });
    }
    with(Section::EdgeBlocks, &|bytes| bytes[..4].fill(0x7f));
    with(Section::EdgeClassFields, &|bytes| bytes[7] = 0xff);
    with(Section::LoneInTarget, &|bytes| bytes[0] ^= 1);
    with(Section::EdgeClassPace, &|bytes| {
        bytes[..8].copy_from_slice(&(-1f64).to_le_bytes());
    });

    // The flag and the sections come together: neither layout reads as the
    // other, nor as both.
    let mut raw = format_3();
    raw.header[HEADER_V3_LAYOUT_FLAGS] &= !(LAYOUT_PACKED_EDGES as u8);
    open_error(&raw);
    let mut raw = RawPackage::parse(monaco_with_edge_arrays()).unwrap();
    raw.header[HEADER_V3_LAYOUT_FLAGS] |= LAYOUT_PACKED_EDGES as u8;
    open_error(&raw);
}
