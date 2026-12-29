//! The compiler's public entry point: [`compile`] a [`CompileRequest`] into a
//! package, with [`CompileProgress`] reports and a [`CancelToken`], ending in a
//! [`CompileResult`] or a [`CompileError`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use osm_pbf_ingest::IngestBuildProfile;
use serde::{Deserialize, Serialize};
use wayfarer_package::format::{PackageFormat, profile_slot};
use wayfarer_package::time_zone::PosixTimeZone;
use wayfarer_package::{AttributeGroups, CancelToken, MobilityProfile};
use wayfarer_road_graph::RoadGraphPackageManifest;

use crate::job::{self, Report};
use crate::prepare_input::InputPreparation;
use wayfarer_package::boundary::Boundary;
use wayfarer_package::clip::ClipPolygon;
use wayfarer_package::container_map::ContainerMap;

use crate::{
    CompileStage, ContainerOptions, ContainerRule, PackageBuildOptions, PackageBuildReport,
    RoadGraphCompileRequest, RouteArchiveCompileRequest, StoredPotentials, StoredTurnMetrics,
    compile_route_archive,
};

/// What to compile, where to, and how. The JSON form (camelCase, unknown
/// fields rejected) is what the `wayfarer compile --request` command and the
/// C ABI take:
///
/// ```json
/// {"input": "monaco.osm.pbf", "output": "routing.mrt", "country": "MC",
///  "timeZone": "Europe/Monaco", "memory": "low", "threads": 2,
///  "profiles": ["wheeled", "on_foot", "legged"]}
/// ```
///
/// Only `input` and `output` are required. In Rust, start from
/// [`CompileRequest::new`] and set the options with its builder methods (or
/// the public fields): the struct is `#[non_exhaustive]`, so options added
/// later don't break callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct CompileRequest {
    /// The OpenStreetMap extract (`.osm.pbf`).
    pub input: PathBuf,
    /// More extracts to compile into the same package, for an area that
    /// crosses their borders (`["slovakia.osm.pbf"]` with Poland as
    /// `input`). They may overlap: a road several extracts hold is there
    /// once, from the newest of them by the date in their headers, or from
    /// the first one given when one has no date. Dates more than a day apart
    /// are warned of ([`CompileResult::input_warnings`]). Extracts of one
    /// date give the same package in any order, but for the default
    /// `graph_id`. The package has one country and one time zone, whichever
    /// extract a road is from. Every extract must be sorted by type and id,
    /// as Geofabrik's and osmium's are. Not for a container.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_inputs: Vec<PathBuf>,
    /// A GeoJSON file (a geometry, feature or feature collection of polygons
    /// and multipolygons, `[lng, lat]`): compile only the roads inside it. A
    /// road or ferry with a node inside is kept whole, however far it runs
    /// outside; one that only crosses the area, with no node inside, is left
    /// out. The package records the polygon's hash (`boundaryHash` in
    /// `wayfarer info`), which doesn't depend on where a ring starts or
    /// which way it runs. Not for a container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<PathBuf>,
    /// Where the package (`routing.mrt`) is written. It is written to a temp
    /// file of the compile's own beside it (`<output>.<process>-<n>.tmp`)
    /// and renamed into place at the very end, so a package
    /// already there is replaced only by a complete one, and kept if the
    /// compile fails or is cancelled. Missing parent directories are created
    /// (and removed again if the compile fails). On Windows a package that
    /// is open (memory-mapped by an engine in any process) can't be replaced:
    /// the compile fails with access denied and leaves it intact, so compile
    /// to a new path and switch the engine over.
    pub output: PathBuf,
    /// Where the compile keeps scratch files (the encoded way facts while the
    /// graph is built). The compile works in a fresh directory of its own
    /// inside it and removes that directory when it ends, whatever the
    /// outcome; nothing else in `scratch_dir` is touched. Default: the
    /// directory of `output`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_dir: Option<PathBuf>,
    /// The package's graph id. Default: the input's file name without
    /// `.osm.pbf` (`monaco` for `monaco.osm.pbf`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_id: Option<String>,
    /// The ISO country code recorded in the package (`"PL"`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The package's time zone, the local time its conditional restrictions
    /// (`no @ (Mo-Fr 07:00-09:00)`) are read in: an IANA zone
    /// (`"Europe/Warsaw"`, from the tzdata the compiler was built with) or a
    /// POSIX TZ rule (`"CET-1CEST,M3.5.0,M10.5.0/3"`). The package stores the
    /// zone's current rule. Default: the country's zone, when all of its
    /// zones follow one rule (`PL`, `MC`, `DE`; not `US` or `ES`); else none,
    /// and the engine reads the restrictions in UTC. A package with a time
    /// zone needs an engine of 0.8 or later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// Memory against speed for the ingest; see [`MemoryProfile`].
    #[serde(default)]
    pub memory: MemoryProfile,
    /// Threads for the compile: a rayon pool of this many is built for it (the
    /// global pool is not used) and the ingest runs this many decode workers,
    /// plus a reader thread. `None` runs on the current rayon pool (the global
    /// one, or the caller's inside `ThreadPool::install`, which is how a
    /// caller sets thread names, stack sizes or priorities) with one decode
    /// worker per thread of that pool (at most two with
    /// [`MemoryProfile::Low`]). The package's bytes are the same for every
    /// thread count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<usize>,
    /// The profiles whose costs the package stores, a column each
    /// (`default` is `wheeled`'s); the engine derives the others' costs from
    /// the package when a profile is first used. A stored column adds about
    /// 8 bytes an edge to the package and is customized when the package
    /// opens; a derived one is computed and held in memory on first use.
    /// The order and repeats don't matter: the same set gives the same
    /// bytes. Default: `["wheeled", "on_foot"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiles: Option<Vec<MobilityProfile>>,
    /// The CCH potentials the package stores, read in place by the engine
    /// instead of built on a profile's first route: a set of `"all"` (every
    /// stored profile's search arcs), profiles (`"wheeled"`, `"on_foot"`, …:
    /// the search arcs of the column the profile routes on, which it must
    /// have) and `"topology"` (what a profile with costs of its own, such as
    /// `"tracked"`, customizes on; built then unless stored). `[]` stores
    /// none. On Poland the car's search arcs add 165 MiB, the walking ones
    /// 236 MiB (and save the first walk 3 s and 1 GB of heap), the topology
    /// 264 MiB. Default: `["wheeled", "on_foot"]`, of those that are
    /// stored profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored_potentials: Option<StoredPotentials>,
    /// The turn metrics the package stores: a set of profiles (`"wheeled"`,
    /// `"on_foot"`, …, each with a stored cost column). An engine reads them
    /// in place: it answers a stored vehicle profile's large matrices from
    /// its metric (about ten times faster than cell by cell), and bounds a
    /// stored walking profile's routes with it (long ones take about a third
    /// less time). A metric about doubles a package (a walking one adds
    /// more), and building it can be the compile's peak memory (see
    /// `docs/design/stored-turn-metrics.md`). Not for a container.
    /// Default: none.
    #[serde(default, skip_serializing_if = "StoredTurnMetrics::is_empty")]
    pub stored_turn_metrics: StoredTurnMetrics,
    /// The optional attribute groups the package stores for bicycle, truck
    /// and lane-level features: a set of `"bicycle"` (cycle networks and
    /// lanes, shoulders, sidepath and dismount), `"truck"` (`maxlength`,
    /// `hgv`, hazmat), `"road_flags"` (HOV, indoor, cash-only tolls),
    /// `"lane_connectivity"` (`type=connectivity` relations), or `"all"`.
    /// No profile reads them yet. All four add about 0.27 % to a package
    /// (0.6 MB on Małopolskie, nearly all of it the bicycle group); the
    /// package lists the groups it stores. Default: none, which stores no
    /// attribute record field beyond revision 1.
    ///
    /// `"elevation"` (not part of `"all"`) stores climb, descent and grades
    /// per road segment, sampled from the [`terrain`](#structfield.terrain)
    /// file, which it needs: about 6 bytes a segment (7.7 MB, 3.3 % on
    /// Małopolskie).
    #[serde(default, skip_serializing_if = "AttributeGroups::is_empty")]
    pub attribute_groups: AttributeGroups,
    /// The terrain file (`.wtr`, from `wayfarer terrain compile`) the
    /// `elevation` group samples heights from; read only with that group,
    /// which needs it. Segments outside the terrain store no elevation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terrain: Option<PathBuf>,
    /// Compile the input as one container of a bundle: the input is the
    /// container clipped with a halo around it, and the nodes beyond the
    /// container's border are written as stubs of its neighbour, with the
    /// portal edges between them. See [`ContainerSpec`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerSpec>,
    /// The package format: format 3 unless set. Format 2 is for engines
    /// older than 0.6, which don't open format 3; it is not part of the JSON
    /// request.
    #[doc(hidden)]
    #[serde(skip)]
    pub package_format: PackageFormat,
    /// Pack the edges' fields (`docs/design/packed-edges.md`), the default.
    /// Without it a package is about a quarter larger and routes the same,
    /// and engines of 0.8 open it; it is not part of the JSON request.
    #[doc(hidden)]
    #[serde(skip, default = "packed_by_default")]
    pub packed_edges: bool,
    /// Test support (feature `road-graph-snapshot`): also writes the road
    /// graph the package is built from to this snapshot file, for the
    /// reference oracle of parity harnesses (`REFERENCE_ROAD_GRAPH`).
    #[doc(hidden)]
    #[serde(skip)]
    pub road_graph_snapshot: Option<PathBuf>,
}

fn packed_by_default() -> bool {
    true
}

impl CompileRequest {
    /// A request with every option at its default.
    pub fn new(input: impl Into<PathBuf>, output: impl Into<PathBuf>) -> Self {
        Self {
            input: input.into(),
            additional_inputs: Vec::new(),
            clip: None,
            output: output.into(),
            scratch_dir: None,
            graph_id: None,
            country: None,
            time_zone: None,
            memory: MemoryProfile::default(),
            threads: None,
            profiles: None,
            stored_potentials: None,
            stored_turn_metrics: StoredTurnMetrics::default(),
            attribute_groups: AttributeGroups::NONE,
            terrain: None,
            container: None,
            packed_edges: true,
            package_format: PackageFormat::V3,
            road_graph_snapshot: None,
        }
    }

    /// See [`CompileRequest::additional_inputs`](#structfield.additional_inputs).
    pub fn additional_inputs<P: Into<PathBuf>>(
        mut self,
        inputs: impl IntoIterator<Item = P>,
    ) -> Self {
        self.additional_inputs = inputs.into_iter().map(Into::into).collect();
        self
    }

    /// See [`CompileRequest::clip`](#structfield.clip).
    pub fn clip(mut self, path: impl Into<PathBuf>) -> Self {
        self.clip = Some(path.into());
        self
    }

    /// See [`CompileRequest::scratch_dir`](#structfield.scratch_dir).
    pub fn scratch_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.scratch_dir = Some(dir.into());
        self
    }

    /// See [`CompileRequest::graph_id`](#structfield.graph_id).
    pub fn graph_id(mut self, graph_id: impl Into<String>) -> Self {
        self.graph_id = Some(graph_id.into());
        self
    }

    /// See [`CompileRequest::country`](#structfield.country).
    pub fn country(mut self, country: impl Into<String>) -> Self {
        self.country = Some(country.into());
        self
    }

    /// See [`CompileRequest::time_zone`](#structfield.time_zone).
    pub fn time_zone(mut self, time_zone: impl Into<String>) -> Self {
        self.time_zone = Some(time_zone.into());
        self
    }

    /// See [`MemoryProfile`].
    pub fn memory(mut self, memory: MemoryProfile) -> Self {
        self.memory = memory;
        self
    }

    /// See [`CompileRequest::threads`](#structfield.threads).
    pub fn threads(mut self, threads: usize) -> Self {
        self.threads = Some(threads);
        self
    }

    /// See [`CompileRequest::profiles`](#structfield.profiles).
    pub fn profiles(mut self, profiles: impl IntoIterator<Item = MobilityProfile>) -> Self {
        self.profiles = Some(profiles.into_iter().collect());
        self
    }

    /// See [`CompileRequest::stored_turn_metrics`](#structfield.stored_turn_metrics).
    pub fn stored_turn_metrics(mut self, stored: StoredTurnMetrics) -> Self {
        self.stored_turn_metrics = stored;
        self
    }

    /// See [`CompileRequest::stored_potentials`](#structfield.stored_potentials).
    pub fn stored_potentials(mut self, stored: StoredPotentials) -> Self {
        self.stored_potentials = Some(stored);
        self
    }

    /// See [`CompileRequest::attribute_groups`](#structfield.attribute_groups).
    pub fn attribute_groups(mut self, groups: AttributeGroups) -> Self {
        self.attribute_groups = groups;
        self
    }

    /// See [`CompileRequest::terrain`](#structfield.terrain).
    pub fn terrain(mut self, path: impl Into<PathBuf>) -> Self {
        self.terrain = Some(path.into());
        self
    }

    /// See [`CompileRequest::container`](#structfield.container).
    pub fn container(mut self, container: ContainerSpec) -> Self {
        self.container = Some(container);
        self
    }

    /// The package build's options: the profiles to store, in slot order
    /// without repeats, so that the same set always gives the same columns.
    /// A container's boundary is read here, so a bad one fails the request
    /// before the compile starts.
    #[cfg(test)]
    pub(crate) fn package_build_options(&self) -> Result<PackageBuildOptions, CompileError> {
        self.package_build_options_with(None)
    }

    /// The build's options; `map` is the map the container names, when it is
    /// already read.
    fn package_build_options_with(
        &self,
        map: Option<&std::sync::Arc<ContainerMap>>,
    ) -> Result<PackageBuildOptions, CompileError> {
        let mut options = PackageBuildOptions::default();
        if let Some(profiles) = &self.profiles {
            let mut profiles = profiles.clone();
            profiles.sort_by_key(|profile| profile_slot(*profile));
            profiles.dedup();
            options.profiles = profiles;
        }
        options.package_format = self.package_format;
        options.packed_edges = self.packed_edges;
        options.stored_potentials = self.stored_potentials.clone();
        options.stored_turn_metrics = self.stored_turn_metrics.clone();
        options.time_zone = self
            .resolved_time_zone()
            .ok()
            .flatten()
            .map(|(_, rule)| rule);
        options.attribute_groups = self.attribute_groups;
        options.terrain = self.terrain.clone();
        // A container's portal bounds come from its search arcs: store
        // every column's unless the request says otherwise.
        if self.container.is_some() && options.stored_potentials.is_none() {
            options.stored_potentials = Some(StoredPotentials::all());
        }
        options.container = self
            .container
            .as_ref()
            .map(|container| container.options(map))
            .transpose()?;
        Ok(options)
    }

    /// The package's time zone, as (the name it is known by, its POSIX
    /// rule): the request's, else the country's (see
    /// [`CompileRequest::time_zone`](#structfield.time_zone)).
    pub(crate) fn resolved_time_zone(&self) -> Result<Option<(String, String)>, CompileError> {
        if let Some(time_zone) = &self.time_zone {
            if let Some(rule) = crate::time_zones::zone_rule(time_zone) {
                return Ok(Some((time_zone.clone(), rule.to_string())));
            }
            if PosixTimeZone::parse(time_zone).is_some() {
                return Ok(Some((time_zone.clone(), time_zone.clone())));
            }
            return Err(CompileError::InvalidRequest(format!(
                "unknown time zone {time_zone:?}: not an IANA zone of tzdata {} nor a POSIX TZ rule",
                crate::time_zones::TZDATA_VERSION
            )));
        }
        Ok(self
            .country
            .as_deref()
            .and_then(|country| crate::time_zones::country_zone(&country.to_ascii_uppercase()))
            .and_then(|zone| {
                crate::time_zones::zone_rule(zone).map(|rule| (zone.to_string(), rule.to_string()))
            }))
    }

    /// The extracts, `input` first.
    fn inputs(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.input).chain(&self.additional_inputs)
    }

    /// Whether the compile starts with [`CompileStage::PrepareInput`].
    pub(crate) fn prepares_input(&self) -> bool {
        self.clip.is_some() || !self.additional_inputs.is_empty()
    }

    /// The clip polygon, read, so that a bad one fails the request before
    /// the compile starts.
    fn read_clip(&self) -> Result<Option<std::sync::Arc<ClipPolygon>>, CompileError> {
        let Some(path) = &self.clip else {
            return Ok(None);
        };
        let invalid = |error: String| {
            CompileError::InvalidRequest(format!("the clip polygon {}: {error}", path.display()))
        };
        let text = std::fs::read_to_string(path).map_err(|error| invalid(error.to_string()))?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| invalid(format!("it is not JSON: {error}")))?;
        let clip = ClipPolygon::from_geojson(&value).map_err(invalid)?;
        Ok(Some(std::sync::Arc::new(clip)))
    }

    /// The graph id the package records: the request's, or one from the input
    /// file's name.
    pub(crate) fn resolved_graph_id(&self) -> String {
        if let Some(graph_id) = &self.graph_id {
            return graph_id.clone();
        }
        self.input
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.trim_end_matches(".osm").to_string())
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| "routing".into())
    }

    fn validate(&self) -> Result<(), CompileError> {
        let invalid = |message: &str| Err(CompileError::InvalidRequest(message.into()));
        if self.inputs().any(|input| input.as_os_str().is_empty()) {
            return invalid("the input path is empty");
        }
        if self
            .clip
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            return invalid("the clip polygon's path is empty");
        }
        if self.output.file_name().is_none() {
            return invalid("the output path names no file");
        }
        if self.inputs().any(|input| same_file(input, &self.output)) {
            return invalid("the output path is the input path");
        }
        if self
            .clip
            .as_ref()
            .is_some_and(|path| same_file(path, &self.output))
        {
            return invalid("the output path is the clip polygon's path");
        }
        let inputs: Vec<&PathBuf> = self.inputs().collect();
        for (at, input) in inputs.iter().enumerate() {
            if inputs[..at].iter().any(|other| same_file(input, other)) {
                return Err(CompileError::InvalidRequest(format!(
                    "the extract {} is given twice",
                    input.display()
                )));
            }
        }
        if let Some(snapshot) = &self.road_graph_snapshot
            && (self.inputs().any(|input| same_file(snapshot, input))
                || same_file(snapshot, &self.output))
        {
            return invalid("the road graph snapshot path is the input or the output path");
        }
        if cfg!(not(feature = "road-graph-snapshot")) && self.road_graph_snapshot.is_some() {
            return invalid("a road graph snapshot needs the road-graph-snapshot feature");
        }
        if self.threads == Some(0) {
            return invalid("the compile needs at least one thread");
        }
        if self.graph_id.as_deref().is_some_and(str::is_empty) {
            return invalid("the graph id is empty");
        }
        if self.country.as_deref().is_some_and(str::is_empty) {
            return invalid("the country code is empty");
        }
        if self.profiles.as_ref().is_some_and(Vec::is_empty) {
            return invalid("the profile list is empty");
        }
        self.resolved_time_zone()?;
        let elevation = self.attribute_groups.contains(AttributeGroups::ELEVATION);
        match (elevation, &self.terrain) {
            (true, None) => return invalid("the elevation group needs a terrain file"),
            (false, Some(_)) => {
                return invalid("a terrain file is read only with the elevation group");
            }
            (true, Some(path)) if path.as_os_str().is_empty() => {
                return invalid("the terrain path is empty");
            }
            _ => {}
        }
        if self.container.is_some() && self.package_format != PackageFormat::V3 {
            return invalid("a container compile writes format 3");
        }
        if self.container.is_some() && self.prepares_input() {
            return invalid("a container compiles from one extract, without a clip polygon");
        }
        if !self.stored_turn_metrics.is_empty() {
            if self.container.is_some() {
                return invalid("a container compile stores no turn metrics");
            }
            if self.package_format != PackageFormat::V3 {
                return invalid("stored turn metrics need format 3");
            }
        }
        Ok(())
    }
}

/// A container compile ([`CompileRequest::container`]): one container of a
/// bundle (`docs/design/format-3.md`, section 6), cut by a container map or
/// by a band along a border.
///
/// By a container map (`wayfarer partition`):
///
/// ```json
/// {"map": "poland.map.json", "container": 3, "haloM": 2000}
/// ```
///
/// The input must hold the container whole, plus at least one edge beyond
/// each of its cut pairs (an extract of the container's extent buffered by
/// `haloM`). The map names the cut's node pairs by OSM way and nodes, and
/// the container's nodes are the ones the cut's ends of the container reach
/// without crossing it; every other node is a stub of the container that
/// owns it, so a container can have several neighbours. Region and bundle
/// ids come from the map.
///
/// By a band along a border, with one neighbour:
///
/// ```json
/// {"boundary": "west.geojson", "regionId": "0123456789abcdef0123456789abcdef",
///  "neighbourId": "fedcba9876543210fedcba9876543210", "bandM": 5000, "haloM": 10000}
/// ```
///
/// The input must hold the container and a halo of `haloM` around its
/// border (an extract clipped with the border buffered by that much). The
/// nodes inside the border and farther than `bandM` from it are the
/// container's, those outside and farther are stubs, and the nodes within
/// `bandM` go to one side or the other by the band's minimum cut. Both
/// containers of a pair, compiled from their own halo inputs with the same
/// border (one with the polygon, one with its complement, or two polygons
/// sharing the line), draw the same cut, so their portal edges match.
///
/// Either way the container also stores its portal bounds (`PortalBound`):
/// per column whose CCH metric it stores, lower bounds on the cost from each
/// entering portal edge to each leaving one. Unless the request sets
/// `storedPotentials`, a container compile stores every column's metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct ContainerSpec {
    /// The container map (JSON, as `wayfarer partition` writes it). With
    /// `container`; not with `boundary`, `regionId`, `neighbourId`,
    /// `bundleId`, `bandM` or `frozenCut`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<PathBuf>,
    /// The container's index in `map`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<u32>,
    /// The container's border: a GeoJSON file with a Polygon or
    /// MultiPolygon (a geometry, a Feature or a FeatureCollection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<PathBuf>,
    /// This container's region id, 32 hex digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_id: Option<String>,
    /// The neighbour's region id, 32 hex digits, different from `regionId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neighbour_id: Option<String>,
    /// The bundle's id, 32 hex digits. Default: zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// How far either side of the border the cut may run, in metres.
    /// Default: 5000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_m: Option<u32>,
    /// The halo the input was clipped with, in metres (recorded). With a
    /// border, more than `bandM`. Default: 10000.
    #[serde(default = "default_halo_m")]
    pub halo_m: u32,
    /// Keep the cut of this package (the neighbour's container, or this
    /// container's previous version) instead of drawing a new one: its
    /// portal edges are the cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_cut: Option<PathBuf>,
}

fn default_band_m() -> u32 {
    5000
}

fn default_halo_m() -> u32 {
    10_000
}

impl ContainerSpec {
    /// A container cut by a band along `boundary`, with the default band
    /// and halo.
    pub fn new(
        boundary: impl Into<PathBuf>,
        region_id: impl Into<String>,
        neighbour_id: impl Into<String>,
    ) -> Self {
        Self {
            map: None,
            container: None,
            boundary: Some(boundary.into()),
            region_id: Some(region_id.into()),
            neighbour_id: Some(neighbour_id.into()),
            bundle_id: None,
            band_m: None,
            halo_m: default_halo_m(),
            frozen_cut: None,
        }
    }

    /// Container `container` of the container map at `map`, with the
    /// default halo.
    pub fn from_map(map: impl Into<PathBuf>, container: u32) -> Self {
        Self {
            map: Some(map.into()),
            container: Some(container),
            boundary: None,
            region_id: None,
            neighbour_id: None,
            bundle_id: None,
            band_m: None,
            halo_m: default_halo_m(),
            frozen_cut: None,
        }
    }

    /// The build's container options, with the map or the boundary read
    /// and checked; `read` is the map when the caller has read it already.
    fn options(
        &self,
        read: Option<&std::sync::Arc<ContainerMap>>,
    ) -> Result<ContainerOptions, CompileError> {
        let invalid = |message: String| CompileError::InvalidRequest(message);
        if let Some(map_path) = &self.map {
            if self.boundary.is_some()
                || self.region_id.is_some()
                || self.neighbour_id.is_some()
                || self.bundle_id.is_some()
                || self.band_m.is_some()
                || self.frozen_cut.is_some()
            {
                return Err(invalid(
                    "a container cut by a map takes only map, container and haloM".into(),
                ));
            }
            let container = self
                .container
                .ok_or_else(|| invalid("the container's map needs its container index".into()))?;
            let map = match read {
                Some(map) => map.clone(),
                None => std::sync::Arc::new(read_map(map_path)?),
            };
            if container as usize >= map.containers.len() {
                return Err(invalid(format!(
                    "the container map has {} containers, not container {container}",
                    map.containers.len()
                )));
            }
            return Ok(ContainerOptions {
                halo_m: self.halo_m,
                rule: ContainerRule::Map { map, container },
            });
        }
        if self.container.is_some() {
            return Err(invalid("a container index needs a map".into()));
        }
        let id = |name: &str, hex: Option<&String>| -> Result<[u8; 16], CompileError> {
            let hex = hex.ok_or_else(|| invalid(format!("the container needs a {name}")))?;
            let mut out = [0u8; 16];
            let valid = hex.len() == 32 && hex.is_ascii();
            for (at, byte) in out.iter_mut().enumerate() {
                *byte = valid
                    .then(|| u8::from_str_radix(&hex[2 * at..2 * at + 2], 16).ok())
                    .flatten()
                    .ok_or_else(|| {
                        invalid(format!("the container's {name} is not 32 hex digits"))
                    })?;
            }
            Ok(out)
        };
        let boundary_path = self
            .boundary
            .as_ref()
            .ok_or_else(|| invalid("the container needs a map or a boundary".into()))?;
        let region_id = id("regionId", self.region_id.as_ref())?;
        let neighbour_id = id("neighbourId", self.neighbour_id.as_ref())?;
        let bundle_id = match &self.bundle_id {
            Some(hex) => id("bundleId", Some(hex))?,
            None => [0; 16],
        };
        if region_id == neighbour_id {
            return Err(invalid(
                "the container and its neighbour have the same id".into(),
            ));
        }
        let band_m = self.band_m.unwrap_or_else(default_band_m);
        if band_m == 0 {
            return Err(invalid("the container's band is empty".into()));
        }
        if self.halo_m <= band_m {
            return Err(invalid(
                "the container's halo must be wider than its band".into(),
            ));
        }
        let text = std::fs::read_to_string(boundary_path).map_err(|error| {
            invalid(format!(
                "cannot read the container's boundary {boundary_path:?}: {error}"
            ))
        })?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| invalid(format!("the container's boundary is not JSON: {error}")))?;
        let boundary = Boundary::from_geojson(&value, f64::from(band_m))
            .map_err(|error| invalid(format!("the container's boundary: {error}")))?;
        Ok(ContainerOptions {
            halo_m: self.halo_m,
            rule: ContainerRule::Band {
                boundary: std::sync::Arc::new(boundary),
                band_m,
                region_id,
                bundle_id,
                neighbour_id,
                frozen_cut: self.frozen_cut.clone(),
            },
        })
    }
}

/// Memory against speed. It changes how much the ingest holds at once (batch
/// and queue sizes) and its default number of decode workers, and so memory
/// use and speed; never the package's bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MemoryProfile {
    /// Large batches and deep queues: the fastest, for desktops and servers.
    #[default]
    Standard,
    /// Small batches and queues and at most two default decode workers: for
    /// phones and other memory-constrained devices.
    Low,
}

impl MemoryProfile {
    fn ingest_profile(self) -> IngestBuildProfile {
        match self {
            Self::Standard => IngestBuildProfile::DesktopFull,
            Self::Low => IngestBuildProfile::MobileOperational,
        }
    }
}

/// One progress report, for every stage alike. Reports arrive in stage order;
/// within a stage `stage_fraction` never decreases, and `overall` never
/// decreases over a compile. The last report of a successful compile is
/// [`CompileStage::WritePackage`] at fraction 1 (`overall` 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct CompileProgress {
    pub stage: CompileStage,
    /// The share of this stage done, 0 to 1, when the stage's size is known:
    /// blobs read in the ingest, steps of the graph and package builds,
    /// bytes written.
    pub stage_fraction: Option<f64>,
    /// The share of the whole compile done, 0 to 1 (stages weighted by their
    /// usual share of the time).
    pub overall: f64,
    /// Diagnostic text in English, such as the objects read so far in the
    /// ingest ("Located 1200 of 1250 nodes in 4000 scanned"). An app shows its
    /// own text per stage.
    pub message: Option<String>,
}

impl CompileProgress {
    /// The report before the compile's first, for a compile of one whole
    /// extract.
    pub fn starting() -> Self {
        Self {
            stage: CompileStage::CollectRoads,
            stage_fraction: None,
            overall: 0.0,
            message: None,
        }
    }

    /// The report before the first of `request`'s compile.
    pub(crate) fn before(request: &CompileRequest) -> Self {
        let stage = if request.prepares_input() {
            CompileStage::PrepareInput
        } else {
            CompileStage::CollectRoads
        };
        Self {
            stage,
            ..Self::starting()
        }
    }

    pub(crate) fn of(report: &Report) -> Self {
        Self {
            stage: report.stage,
            stage_fraction: report.fraction,
            overall: report.overall,
            message: (!report.message.is_empty()).then(|| report.message.clone()),
        }
    }
}

/// The package a compile wrote. Later releases may add fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CompileResult {
    /// The package's path (the request's `output`).
    pub package: PathBuf,
    pub byte_len: u64,
    /// The package's dataset hash: what overlay sets and results bind to.
    /// In format 3 the identity hash; in format 2 the root checksum, as
    /// [`Self::content_hash`].
    pub dataset_hash: String,
    /// The package's root checksum, over every byte of the file.
    pub content_hash: String,
    /// The package layout version (`ROUTING_PACKAGE_FORMAT_VERSION`).
    pub format_version: u32,
    /// The costing model the package's costs were baked with.
    pub costing_model_version: u32,
    pub graph_id: String,
    pub country: Option<String>,
    /// The package's time zone, as the request or its country named it
    /// (`"Europe/Warsaw"`); `None`: UTC. See
    /// [`CompileRequest::time_zone`](#structfield.time_zone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// Nodes and directed edges in the package.
    pub node_count: u64,
    pub edge_count: u64,
    /// What to know about the extracts of a compile with a clip polygon or
    /// several extracts, in English: dates more than a day apart, an extract
    /// without a date or without roads in the polygon, or speed limits read
    /// as another country's. Empty (and left out of the JSON) otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_warnings: Vec<String>,
    /// What the package build stored (restrictions, shapes, pieces, ...)
    /// and its timings.
    pub report: PackageBuildReport,
    /// The road graph's own manifest: counts before the package build and its
    /// quality evaluation.
    #[serde(skip)]
    pub graph_manifest: RoadGraphPackageManifest,
}

/// Why a compile did not produce a package.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CompileError {
    /// The request cannot be compiled as given (no thread, an output path
    /// without a file name, ...). Nothing was started.
    #[error("invalid compile request: {0}")]
    InvalidRequest(String),
    /// The cancel token was cancelled. No package, temporary file or scratch
    /// directory is left behind.
    #[error("the routing compile was cancelled")]
    Cancelled,
    /// The compile failed (unreadable input, no space, a graph the package
    /// cannot hold, ...). Nothing is left behind either.
    #[error("{0}")]
    Failed(String),
}

impl CompileError {
    /// A stable id for the kind of error: `"invalid_request"`, `"cancelled"`
    /// or `"failed"`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::Cancelled => "cancelled",
            Self::Failed(_) => "failed",
        }
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

/// `{"code": "...", "message": "..."}`.
impl Serialize for CompileError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut error = serializer.serialize_struct("CompileError", 2)?;
        error.serialize_field("code", self.code())?;
        error.serialize_field("message", &self.to_string())?;
        error.end()
    }
}

impl From<String> for CompileError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<job::Cancelled> for CompileError {
    fn from(_: job::Cancelled) -> Self {
        Self::Cancelled
    }
}

/// So callers that return `Result<_, String>` can keep using `?`.
impl From<CompileError> for String {
    fn from(error: CompileError) -> Self {
        error.to_string()
    }
}

/// Compiles `request.input` (and its `additional_inputs`, cut to its `clip`
/// polygon) into a routing package at `request.output`.
///
/// Made to run inside an app's process, on a background thread:
///
/// - `on_progress` gets every stage's reports, ingest included
///   ([`CompileProgress`]). It may be called from the compile's pool
///   threads, hence `Send`.
/// - `cancel` is checked at least every second or so in every stage on a
///   desktop; once it is cancelled the compile stops with
///   [`CompileError::Cancelled`].
/// - On cancel and on error the scratch directory, any partial package and
///   any directory the compile created are removed; a package at
///   `request.output` from before is kept.
/// - It prints nothing, never exits the process, installs no allocator and
///   reads no environment or working directory: every path comes from the
///   request.
pub fn compile(
    request: &CompileRequest,
    cancel: &CancelToken,
    on_progress: impl FnMut(&CompileProgress) + Send,
) -> Result<CompileResult, CompileError> {
    let mut on_progress = on_progress;
    compile_reporting(request, &|| cancel.is_cancelled(), &mut |report| {
        on_progress(&CompileProgress::of(report))
    })
}

/// The container map at `path`, read and checked.
pub(crate) fn read_map(path: &Path) -> Result<ContainerMap, CompileError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        CompileError::InvalidRequest(format!("cannot read the container map {path:?}: {error}"))
    })?;
    ContainerMap::from_json(&text)
        .map_err(|error| CompileError::InvalidRequest(format!("the container map: {error}")))
}

/// [`compile`] of a request whose container names `map`, already read: a
/// bundle's compiles share it, tens of megabytes of JSON for a continent.
pub(crate) fn compile_with_map(
    request: &CompileRequest,
    map: &std::sync::Arc<ContainerMap>,
    cancel: &CancelToken,
) -> Result<CompileResult, CompileError> {
    compile_resolved(request, Some(map), &|| cancel.is_cancelled(), &mut |_| {})
}

/// [`compile`], polling `should_cancel` (tests count the polls) and sending
/// the internal reports.
pub(crate) fn compile_reporting(
    request: &CompileRequest,
    should_cancel: &(dyn Fn() -> bool + Sync),
    on_report: &mut (dyn FnMut(&Report) + Send),
) -> Result<CompileResult, CompileError> {
    compile_resolved(request, None, should_cancel, on_report)
}

fn compile_resolved(
    request: &CompileRequest,
    map: Option<&std::sync::Arc<ContainerMap>>,
    should_cancel: &(dyn Fn() -> bool + Sync),
    on_report: &mut (dyn FnMut(&Report) + Send),
) -> Result<CompileResult, CompileError> {
    request.validate()?;
    let mut package_options = request.package_build_options_with(map)?;
    let clip = request.read_clip()?;
    package_options.clip_hash = clip.as_ref().map(|clip| clip.hash());
    let preparation = request.prepares_input().then(|| InputPreparation {
        inputs: request.inputs().cloned().collect(),
        clip,
        country: request.country.clone(),
    });
    let graph_id = request.resolved_graph_id();
    let scratch_root = match &request.scratch_dir {
        Some(dir) => dir.clone(),
        None => request
            .output
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
    };
    // Directories the compile may create (the output's and the scratch's
    // missing parents): removed again at the end if they are left empty.
    let mut created = missing_ancestors(&scratch_root);
    if let Some(parent) = request.output.parent() {
        created.extend(missing_ancestors(parent));
    }
    let scratch = fresh_scratch_dir(&scratch_root, &request.output);
    let internal = RouteArchiveCompileRequest {
        preparation,
        graph: RoadGraphCompileRequest {
            input_pbf_path: request.input.clone(),
            temp_dir: scratch,
            graph_id: graph_id.clone(),
            country_code: request.country.clone(),
            build_profile: request.memory.ingest_profile(),
            segment_order: crate::SegmentOrder::Topology,
        },
        route_archive_path: request.output.clone(),
        road_graph_snapshot: request.road_graph_snapshot.clone(),
        threads: request.threads,
        package_options,
    };
    let result = compile_route_archive(&internal, should_cancel, on_report);
    // Deepest first, so a parent goes once its children have.
    created.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    created.dedup();
    for dir in created {
        let _ = std::fs::remove_dir(dir);
    }
    let written = result?;
    Ok(CompileResult {
        package: request.output.clone(),
        byte_len: written.byte_len,
        dataset_hash: written.dataset_hash,
        content_hash: written.content_hash,
        format_version: written.format_version,
        costing_model_version: written.costing_model_version,
        graph_id,
        country: request.country.clone(),
        time_zone: request.resolved_time_zone()?.map(|(name, _)| name),
        node_count: written.node_count,
        edge_count: written.edge_count,
        input_warnings: written.input_warnings,
        report: written.report,
        graph_manifest: written.graph_manifest,
    })
}

/// `dir` and those of its ancestors that do not exist.
fn missing_ancestors(dir: &Path) -> Vec<PathBuf> {
    dir.ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .take_while(|ancestor| !ancestor.exists())
        .map(Path::to_path_buf)
        .collect()
}

/// A path inside `root` that does not exist yet, named after the package:
/// `<root>/<output file name>.scratch-<process id>-<n>`.
fn fresh_scratch_dir(root: &Path, output: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "routing.mrt".into());
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{name}.scratch-{}-{n}", std::process::id()));
        if !dir.exists() {
            return dir;
        }
    }
}

/// For the `wayfarer` binary's host protocol (protocol version 1), which
/// sends the ingest's own counts and pass names; not for other use, and not
/// covered by the crate's API guarantees.
#[doc(hidden)]
pub mod host_protocol {
    use super::*;

    /// What a report carries beyond [`CompileProgress`].
    pub struct Detail<'a> {
        /// Objects read (ingest), ways pushed (graph) or bytes written
        /// (write); 0 where the stage counts nothing.
        pub rows_written: usize,
        /// Set when the report forwards one of the ingest's own.
        pub ingest: Option<IngestDetail<'a>>,
    }

    pub struct IngestDetail<'a> {
        /// The ingest pass (`ingest_pass1_index`, `ingest_pass2_ways`, ...).
        pub stage: &'static str,
        pub batches_read: usize,
        pub objects_read: usize,
        pub message: &'a str,
        /// The ingest's own fraction (not clamped).
        pub fraction: Option<f64>,
    }

    /// [`compile`](super::compile), with each report's [`Detail`].
    pub fn compile(
        request: &CompileRequest,
        cancel: &CancelToken,
        on_progress: impl FnMut(&CompileProgress, &Detail<'_>) + Send,
    ) -> Result<CompileResult, CompileError> {
        let mut on_progress = on_progress;
        compile_reporting(request, &|| cancel.is_cancelled(), &mut |report| {
            let detail = Detail {
                rows_written: report.rows_written,
                ingest: report.ingest.as_ref().map(|ingest| IngestDetail {
                    stage: ingest.stage.as_str(),
                    batches_read: ingest.batches_read,
                    objects_read: ingest.objects_read,
                    message: &ingest.message,
                    fraction: ingest.fraction,
                }),
            };
            on_progress(&CompileProgress::of(report), &detail)
        })
    }
}
/// Whether `a` and `b` name one file: the same path, or paths that lead to
/// one file through `..`, links or case (compared as files where they
/// exist, not as strings).
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let (Ok(first), Ok(second)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        // A path that doesn't exist names no file the other could be.
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        first.dev() == second.dev() && first.ino() == second.ino()
    }
    #[cfg(not(unix))]
    {
        // Std has no stable file id elsewhere: compare the resolved paths,
        // which catches `..`, symbolic links and case, though not hard links.
        let _ = (first, second);
        matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
    }
}
