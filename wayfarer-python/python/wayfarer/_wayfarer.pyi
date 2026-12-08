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
    IsochroneRequest,
    IsochroneResult,
    MapMatchRequest,
    MapMatchResult,
    MatrixRequest,
    MatrixResult,
    NearestRequest,
    NearestResult,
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
    SnapRequest,
    SnapResult,
)

__version__: Final[str]
#: The schema/ file name of each method's request, by method name.
REQUEST_SCHEMAS: Final[dict[str, str]]
#: The most cells one matrix request may hold (`wayfarer::limits`).
MAX_MATRIX_CELLS: Final[int]
#: The most targets one nearest request may hold (`wayfarer::limits`).
MAX_NEAREST_TARGETS: Final[int]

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

def compile_request(
    request: CompileRequest | Mapping[str, Any] | str,
    *,
    progress: Callable[[CompileProgress], object] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> CompileResult: ...
def verify(path: _StrPath) -> dict[str, Any]: ...
def versions() -> dict[str, Any]: ...
