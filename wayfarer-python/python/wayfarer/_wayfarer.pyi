"""Type stubs of the native module (src/lib.rs). Use the `wayfarer` package,
which re-exports these with keyword forms on top."""

import os
import pathlib
from collections.abc import Callable, Mapping, Sequence
from typing import Any, Final

from .types import (
    AreaIsochroneRequest,
    AreaIsochroneResult,
    CompileProgress,
    CompileRequest,
    CompileResult,
    CriticalityWorkflowRequest,
    CriticalityWorkflowResult,
    IsochroneRequest,
    IsochroneResult,
    MapMatchRequest,
    MapMatchResult,
    MatrixRequest,
    MatrixResult,
    NearestRequest,
    NearestResult,
    NetworkExportRequest,
    OptimizeTripRequest,
    OptimizeTripResult,
    ProjectRequest,
    ProjectResult,
    RouteRequest,
    RouteResult,
    SarCoverageRequest,
    SarCoverageResult,
    SarReachRequest,
    SarReachResult,
    SarTeamsRequest,
    SarTeamsResult,
    ScenarioWorkflowRequest,
    ScenarioWorkflowResult,
    SnapRequest,
    SnapResult,
    TrafficSpeeds,
    TravelTimeRasterRequest,
    TravelTimeRasterSummary,
)

__version__: Final[str]
#: The schema/ file name of each method's request, by method name.
REQUEST_SCHEMAS: Final[dict[str, str]]
#: The most cells one matrix request may hold (`wayfarer::limits`).
MAX_MATRIX_CELLS: Final[int]
#: The most targets one nearest request may hold (`wayfarer::limits`).
MAX_NEAREST_TARGETS: Final[int]
#: The most candidates one criticality scan may have (`wayfarer::limits`).
MAX_CRITICALITY_CANDIDATES: Final[int]
#: The most overlays one request may carry (`wayfarer::limits`).
MAX_OVERLAYS: Final[int]
#: The most points the overlays of one request may have in all.
MAX_OVERLAY_POINTS: Final[int]

_StrPath = str | os.PathLike[str]

class CancelToken:
    """Cancels the requests it is passed to, from any thread."""

    def __init__(self) -> None: ...
    def cancel(self) -> None: ...
    @property
    def cancelled(self) -> bool: ...

class Engine:
    def __init__(
        self,
        path: _StrPath,
        *,
        memory_profile: str = "desktop",
        memory_budget_bytes: int | None = None,
        matrix_preparation_bytes: int | None = None,
        trust_token: str | None = None,
        warm_up: bool = False,
    ) -> None: ...
    @property
    def path(self) -> pathlib.Path: ...
    @property
    def closed(self) -> bool: ...
    def close(self) -> None: ...
    def info(self) -> dict[str, Any]: ...
    def route(
        self,
        request: RouteRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> RouteResult: ...
    def matrix(
        self,
        request: MatrixRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> MatrixResult: ...
    def nearest(
        self,
        request: NearestRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> NearestResult: ...
    def trip(
        self,
        request: OptimizeTripRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> OptimizeTripResult: ...
    def isochrone(
        self,
        request: IsochroneRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> IsochroneResult: ...
    def area_isochrone(
        self,
        request: AreaIsochroneRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> AreaIsochroneResult: ...
    def match(
        self,
        request: MapMatchRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> MapMatchResult: ...
    def snap(self, request: SnapRequest | Mapping[str, Any] | str) -> SnapResult: ...
    def project(self, request: ProjectRequest | Mapping[str, Any] | str) -> ProjectResult: ...
    def scenario(
        self,
        request: ScenarioWorkflowRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> ScenarioWorkflowResult: ...
    def criticality(
        self,
        request: CriticalityWorkflowRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> CriticalityWorkflowResult: ...
    def pairwise(
        self,
        sources: Sequence[tuple[float, float]],
        targets: Sequence[tuple[float, float]],
        profile: str = "wheeled",
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> dict[str, list[Any]]: ...
    def sar_reach(
        self,
        request: SarReachRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> SarReachResult: ...
    def sar_plan_teams(
        self,
        request: SarTeamsRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> SarTeamsResult: ...
    def sar_coverage(
        self, request: SarCoverageRequest | Mapping[str, Any] | str
    ) -> SarCoverageResult: ...
    def export_network(
        self,
        request: NetworkExportRequest | Mapping[str, Any] | str,
        *,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> dict[str, Any]: ...
    def travel_time_raster(
        self,
        request: TravelTimeRasterRequest | Mapping[str, Any] | str,
        *,
        path: _StrPath | None = None,
        terrain: _StrPath | None = None,
        compress: bool = True,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> TravelTimeRasterSummary: ...
    def bind_traffic_speeds(
        self, speeds: TrafficSpeeds | Mapping[str, Any] | str
    ) -> dict[str, Any]: ...
    def utc_ms_from_local_ms(self, local_ms: int) -> int: ...

def compile_request(
    request: CompileRequest | Mapping[str, Any] | str,
    *,
    progress: Callable[[CompileProgress], object] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> CompileResult: ...
def verify(path: _StrPath) -> dict[str, Any]: ...
def versions() -> dict[str, Any]: ...
def traffic_speeds_from_text(text: str, *, csv: bool | None = None) -> dict[str, Any]: ...
def default_pace_model() -> dict[str, Any]: ...
def calibrate_pace_tracks(
    gpx: Sequence[str] = ...,
    tracks: Sequence[Sequence[tuple[float, float, float | None, int]]] = ...,
    *,
    base: Mapping[str, Any] | None = None,
    label: str = "",
    trail: str = "unknown",
    refit_curve: bool = True,
    prior_segments: int | None = None,
    min_tracks_for_spread: int | None = None,
) -> dict[str, Any]: ...
def compile_terrain(
    heights: Sequence[Sequence[_StrPath]],
    output: _StrPath,
    bbox: tuple[float, float, float, float],
    *,
    land_cover: Sequence[_StrPath] = ...,
    osm: _StrPath | None = None,
    spacing: int = 120,
    threads: int | None = None,
    cache_mib: int = 64,
    scratch_dir: _StrPath | None = None,
    attribution: str | None = None,
    progress: Callable[[dict[str, Any]], object] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> dict[str, Any]: ...
