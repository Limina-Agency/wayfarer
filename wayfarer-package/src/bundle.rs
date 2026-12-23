//! A bundle of regions: containers compiled with halos
//! ([`crate::region::container_seam`]), their portal edges matched across
//! neighbours, and the overlay their portal bounds ([`Section::PortalBound`])
//! make (`docs/design/format-3.md`, section 6).
//!
//! The overlay's states are entering portal edges: being at the source of
//! one, about to cross into its region. From there a region's bounds lead to
//! the source of each of its leaving portal edges, and a leaving edge of one
//! region is an entering edge of the neighbour that names it by the same
//! reference. A distance between two nodes is then the least of the direct
//! distance inside one region, and the origin region's distance to a leaving
//! portal, the overlay from there, and the target region's distance from an
//! entering portal. Every piece is a lower bound on the cost of the part of
//! a route it stands for, so the sum is a lower bound on the route's cost:
//! what the engine needs to guide a search across regions.

use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::format::{PackageFile, PortalRef, RoutingPackageError, Section, Sections};
use crate::region::{cch_distances, leaving_turn_floors};

/// One region of an [`Overlay`]: its view, its entering and leaving portal
/// edges ([`Sections::portal_sides`]) and their sources.
struct Region<'a> {
    view: Sections<'a>,
    entering_sources: Vec<u32>,
    leaving_sources: Vec<u32>,
    /// The least cost of the turn onto each leaving edge.
    leaving_floors: Vec<f64>,
    /// Per leaving edge, the (region, entering row) it crosses into.
    crosses_into: Vec<Option<(usize, usize)>>,
}

/// The overlay of a set of regions' portal bounds, for one cost column.
pub struct Overlay<'a> {
    column: usize,
    regions: Vec<Region<'a>>,
}

/// How a set of regions' portals matched ([`Overlay::new`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayMatch {
    /// Leaving portal edges whose reference a neighbour lists as entering.
    pub matched: usize,
    /// Leaving portal edges no other region lists as entering.
    pub unmatched: usize,
}

#[derive(PartialEq)]
struct State(f64, usize, usize);
impl Eq for State {}
impl PartialOrd for State {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for State {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .0
            .total_cmp(&self.0)
            .then_with(|| (other.1, other.2).cmp(&(self.1, self.2)))
    }
}

impl<'a> Overlay<'a> {
    /// The overlay of `views` (regions with portal bounds for `column`),
    /// with each leaving portal edge matched to the region that lists the
    /// same reference as entering. Fails when a region stores no bounds for
    /// the column.
    pub fn new(
        views: &[Sections<'a>],
        column: usize,
    ) -> Result<(Self, OverlayMatch), RoutingPackageError> {
        let mut entering_at = FxHashMap::<PortalRef, (usize, usize)>::default();
        let mut regions = Vec::with_capacity(views.len());
        for (at, view) in views.iter().enumerate() {
            if view.portal_bounds(column).is_none() {
                return Err(RoutingPackageError::Unsupported(format!(
                    "region {at} stores no portal bounds for column {column}"
                )));
            }
            let (entering, leaving) = view.portal_sides();
            let source =
                |index: &u32| view.edge_source(view.portal_edge(*index as usize).edge as usize);
            for (row, index) in entering.iter().enumerate() {
                entering_at
                    .entry(view.portal_ref(*index as usize))
                    .or_insert((at, row));
            }
            regions.push(Region {
                view: *view,
                entering_sources: entering.iter().map(source).collect(),
                leaving_sources: leaving.iter().map(source).collect(),
                leaving_floors: leaving_turn_floors(view, &leaving),
                crosses_into: vec![None; leaving.len()],
            });
        }
        let mut found = OverlayMatch::default();
        for (at, region) in regions.iter_mut().enumerate() {
            let view = region.view;
            let (_, leaving) = view.portal_sides();
            for (column_at, index) in leaving.iter().enumerate() {
                let into = entering_at
                    .get(&view.portal_ref(*index as usize))
                    .copied()
                    .filter(|(other, _)| *other != at);
                match into {
                    Some(_) => found.matched += 1,
                    None => found.unmatched += 1,
                }
                region.crosses_into[column_at] = into;
            }
        }
        Ok((Self { column, regions }, found))
    }

    /// A lower bound on the cost from node `from` of region `from_region`
    /// to node `to` of region `to_region` (nodes the regions own), in the
    /// column's metric: `f64::INFINITY` when the overlay finds no way.
    pub fn distance(&self, from_region: usize, from: u32, to_region: usize, to: u32) -> f64 {
        let column = self.column;
        let origin = &self.regions[from_region];
        let target = &self.regions[to_region];
        let mut best = f64::INFINITY;
        if from_region == to_region {
            best =
                cch_distances(&origin.view, column, &[from], &[to]).map_or(f64::INFINITY, |d| d[0]);
        }
        // The target region's distances from its entering portals.
        let into_target = cch_distances(&target.view, column, &target.entering_sources, &[to])
            .unwrap_or_default();
        let mut label: Vec<Vec<f64>> = self
            .regions
            .iter()
            .map(|region| vec![f64::INFINITY; region.entering_sources.len()])
            .collect();
        let mut heap = BinaryHeap::new();
        let out_of_origin = cch_distances(&origin.view, column, &[from], &origin.leaving_sources)
            .unwrap_or_default();
        for (leaving, distance) in out_of_origin.iter().enumerate() {
            let distance = distance + origin.leaving_floors[leaving];
            if let Some((region, row)) = origin.crosses_into[leaving]
                && distance < label[region][row]
            {
                label[region][row] = distance;
                heap.push(State(distance, region, row));
            }
        }
        while let Some(State(distance, region, row)) = heap.pop() {
            if distance > label[region][row] || distance >= best {
                continue;
            }
            if region == to_region {
                best = best.min(distance + into_target.get(row).copied().unwrap_or(f64::INFINITY));
            }
            let here = &self.regions[region];
            let bounds = here.view.portal_bounds(column).expect("checked in new");
            let width = here.leaving_sources.len();
            for leaving in 0..width {
                let Some((next, next_row)) = here.crosses_into[leaving] else {
                    continue;
                };
                let value = distance + f64::from(bounds[row * width + leaving]);
                if value < label[next][next_row] {
                    label[next][next_row] = value;
                    heap.push(State(value, next, next_row));
                }
            }
        }
        best
    }
}

/// A bundle's manifest (`manifest.json`): its regions, what names each, and
/// how their portals matched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// The manifest layout (1).
    pub manifest_version: u32,
    /// The bundle id the regions share, 32 hex digits.
    pub bundle_id: String,
    pub regions: Vec<ManifestRegion>,
    /// Per column with portal bounds in every region: how the portals
    /// matched.
    pub overlay: Vec<ManifestColumn>,
}

/// One region of a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestRegion {
    /// The package's path, relative to the manifest.
    pub path: String,
    pub region_id: String,
    pub dataset_hash: String,
    pub content_hash: String,
    pub boundary_hash: String,
    /// The neighbours' region ids.
    pub neighbours: Vec<String>,
    pub portal_edges_entering: usize,
    pub portal_edges_leaving: usize,
    /// The columns whose portal bounds the package stores.
    pub portal_bound_columns: Vec<usize>,
}

/// A column of a [`Manifest`]'s overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestColumn {
    pub column: usize,
    #[serde(flatten)]
    pub portals: OverlayMatch,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Manifest {
    /// The manifest of `regions` (path relative to the manifest, package),
    /// which must be regions of one bundle with distinct ids.
    pub fn new(regions: &[(String, &PackageFile)]) -> Result<Self, RoutingPackageError> {
        let unsupported = |message: String| RoutingPackageError::Unsupported(message);
        let mut entries = Vec::with_capacity(regions.len());
        let mut bundle_id = None;
        for (path, file) in regions {
            let info = file
                .region_info()
                .filter(|_| file.has_section(Section::PortalEdge))
                .ok_or_else(|| unsupported(format!("{path} is not a region with portals")))?;
            if *bundle_id.get_or_insert(info.bundle_id) != info.bundle_id {
                return Err(unsupported(format!("{path} is in another bundle")));
            }
            let view = file.view();
            let (entering, leaving) = view.portal_sides();
            entries.push(ManifestRegion {
                path: path.clone(),
                region_id: hex(&info.region_id),
                dataset_hash: file.dataset_hash().to_string(),
                content_hash: file.content_hash().to_string(),
                boundary_hash: hex(&info.boundary_hash),
                neighbours: file
                    .region_neighbours()
                    .unwrap_or_default()
                    .iter()
                    .map(|neighbour| hex(&neighbour.region_id))
                    .collect(),
                portal_edges_entering: entering.len(),
                portal_edges_leaving: leaving.len(),
                portal_bound_columns: (0..32)
                    .filter(|column| view.portal_bound_columns & (1 << column) != 0)
                    .collect(),
            });
        }
        let mut ids: Vec<&String> = entries.iter().map(|entry| &entry.region_id).collect();
        ids.sort();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(unsupported("two regions share an id".into()));
        }
        let views: Vec<Sections<'_>> = regions.iter().map(|(_, file)| file.view()).collect();
        let shared = views.iter().fold(u32::MAX, |columns, view| {
            columns & view.portal_bound_columns
        });
        let mut overlay = Vec::new();
        for column in (0..32).filter(|column| shared & (1 << column) != 0) {
            let (_, portals) = Overlay::new(&views, column)?;
            overlay.push(ManifestColumn { column, portals });
        }
        Ok(Self {
            manifest_version: 1,
            bundle_id: hex(&bundle_id.unwrap_or_default()),
            regions: entries,
            overlay,
        })
    }
}
