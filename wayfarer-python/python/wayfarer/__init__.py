"""Offline routing in-process: compile an OpenStreetMap extract into a routing
package, then answer route, matrix, nearest, trip, isochrone, map matching,
snap, hazard scenario and criticality requests on it, with no server and no
network.

>>> import wayfarer
>>> wayfarer.compile("monaco-latest.osm.pbf", "monaco.mrt", country="MC")  # doctest: +SKIP
>>> engine = wayfarer.Engine("monaco.mrt")  # doctest: +SKIP
>>> route = engine.route_points([(43.7397, 7.4275), (43.7290, 7.4160)])  # doctest: +SKIP
>>> route["distanceM"], route["durationS"]  # doctest: +SKIP

Requests and results are the JSON shapes of the C library and the CLI's
``--request`` files (camelCase keys, snake_case enum values; ``schema/`` in
the repository has a JSON Schema for each), as dicts. :mod:`wayfarer.types`
has them as ``TypedDict`` s. The keyword forms (``route_points``,
``matrix_points``, ...) build the common requests from ``(lat, lng)`` points.

``wayfarer.geo`` (``pip install wayfarer-routing[geo]``) runs isochrones,
matrices, nearest facilities, routes, map matching, hazard scenarios and
critical-road scans on GeoDataFrames, and
``wayfarer.duckdb`` (``[duckdb]``) registers SQL functions.

Points are WGS 84 latitude and longitude (EPSG:4326). A ``(lat, lng)`` tuple
is latitude first; an object with ``__geo_interface__`` (a shapely Point, a
GeoJSON Point dict) is longitude first, as GeoJSON is.
"""

from __future__ import annotations

import os
from collections.abc import Callable, Iterable, Mapping, Sequence
from typing import TYPE_CHECKING, Any, Union

from . import errors
from ._wayfarer import (
    MAX_CRITICALITY_CANDIDATES,
    MAX_MATRIX_CELLS,
    MAX_NEAREST_TARGETS,
    MAX_OVERLAY_POINTS,
    MAX_OVERLAYS,
    REQUEST_SCHEMAS,
    CancelToken,
    __version__,
    verify,
    versions,
)
from ._wayfarer import Engine as _NativeEngine
from ._wayfarer import compile_request as _compile_request
from .errors import (
    CancelledError,
    CompileError,
    DeadlineExceededError,
    InternalError,
    InvalidRequestError,
    PackageError,
    RouteError,
    WayfarerError,
    WayfarerWarning,
)

if TYPE_CHECKING:
    from .types import (
        CompileProgress,
        CompileResult,
        CriticalityWorkflowResult,
        IsochroneResult,
        MapMatchResult,
        MatrixResult,
        NearestResult,
        OptimizeTripResult,
        RouteResult,
        ScenarioWorkflowResult,
        SnapResult,
    )

__all__ = [
    "MAX_CRITICALITY_CANDIDATES",
    "MAX_MATRIX_CELLS",
    "MAX_NEAREST_TARGETS",
    "MAX_OVERLAYS",
    "MAX_OVERLAY_POINTS",
    "REQUEST_SCHEMAS",
    "CancelToken",
    "CancelledError",
    "CompileError",
    "DeadlineExceededError",
    "Engine",
    "InternalError",
    "InvalidRequestError",
    "PackageError",
    "PointLike",
    "RouteError",
    "WayfarerError",
    "WayfarerWarning",
    "__version__",
    "compile",
    "compile_request",
    "errors",
    "point",
    "verify",
    "versions",
]

#: A point: ``(lat, lng)``, ``{"lat": ..., "lng": ...}``, or an object with a
#: ``__geo_interface__`` Point (longitude first).
PointLike = Union[Sequence[float], Mapping[str, Any], Any]  # noqa: UP007 (an alias evaluated at import on 3.10)

StrPath = Union[str, "os.PathLike[str]"]


def point(value: PointLike) -> dict[str, float]:
    """``value`` as the engine's ``{"lat", "lng"}`` point.

    Takes a ``(lat, lng)`` pair (latitude first), a ``{"lat", "lng"}``
    mapping, or anything with a ``__geo_interface__`` Point, such as a
    shapely Point or a GeoJSON Point dict (longitude first, as GeoJSON is).
    """
    geo = getattr(value, "__geo_interface__", None)
    if geo is None and isinstance(value, Mapping) and "type" in value:
        geo = value
    if geo is not None:
        if geo.get("type") != "Point":
            raise InvalidRequestError(
                f"expected a Point, not a {geo.get('type')}", "invalid_argument"
            )
        lng, lat = geo["coordinates"][:2]
        return {"lat": float(lat), "lng": float(lng)}
    if isinstance(value, Mapping):
        return {"lat": float(value["lat"]), "lng": float(value["lng"])}
    lat, lng = value
    return {"lat": float(lat), "lng": float(lng)}


def _without_none(values: Mapping[str, Any]) -> dict[str, Any]:
    return {key: value for key, value in values.items() if value is not None}


class Engine(_NativeEngine):
    """An open routing package and the engine over it.

    ``Engine(path, *, memory_profile="desktop", memory_budget_bytes=None,
    trust_token=None, warm_up=False)`` opens the package (memory-mapped, so
    cheap). Each request method takes the request as a dict (or JSON text)
    in the shape of ``schema/`` and returns the result as a dict; ``timeout``
    (seconds) and ``cancel`` (a :class:`CancelToken`) stop it with
    :class:`DeadlineExceededError` or :class:`CancelledError`, and on the
    main thread Ctrl-C does too.

    Searches run with the GIL released: one engine serves several Python
    threads at once (``concurrent.futures.ThreadPoolExecutor``), and that is
    how ``wayfarer.geo`` runs its batches. ``close()`` (or a ``with`` block)
    releases the package; requests in flight finish first.
    """

    @classmethod
    def open(cls, path: StrPath, **options: Any) -> Engine:
        """Opens the package at ``path``; the same as ``Engine(path, ...)``."""
        return cls(path, **options)

    def __enter__(self) -> Engine:
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    # The keyword forms of the common requests. Each builds the request dict
    # and calls the method that takes it, so `**extra` can carry any other
    # top-level field of the request (camelCase, as in schema/).

    def route_points(
        self,
        points: Iterable[PointLike],
        profile: str = "wheeled",
        *,
        alternatives: int | None = None,
        geometry_format: str | None = None,
        include: Sequence[str] | None = None,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        departure_at_ms: int | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> RouteResult:
        """Routes through ``points`` (two or more) in order.

        ``alternatives`` asks for that many alternative routes;
        ``geometry_format`` is ``"points"`` (the default), ``"polyline6"`` or
        ``"geojson"``; ``include`` names optional parts (``"segments"``,
        ``"legs"``, ...); ``overlays`` are closures and other overlays;
        ``options`` is the request's ``options`` object.
        """
        request: dict[str, Any] = {
            "locations": [{"point": point(p)} for p in points],
            "profile": profile,
        }
        request_options = dict(options or {})
        if alternatives is not None:
            request_options.setdefault("alternatives", {})["requestedAlternativeCount"] = (
                alternatives
            )
        request.update(
            _without_none(
                {
                    "geometryFormat": geometry_format,
                    "include": list(include) if include is not None else None,
                    "overlays": list(overlays) if overlays is not None else None,
                    "options": request_options or None,
                    "departureAtMs": departure_at_ms,
                }
            )
        )
        request.update(extra)
        return self.route(request, timeout=timeout, cancel=cancel)

    def matrix_points(
        self,
        sources: Iterable[PointLike],
        targets: Iterable[PointLike] | None = None,
        profile: str = "wheeled",
        *,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        departure_at_ms: int | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> MatrixResult:
        """The matrix from every source to every target (``targets``
        defaults to ``sources``); at most ``MAX_MATRIX_CELLS`` cells."""
        source_points = [point(p) for p in sources]
        target_points = source_points if targets is None else [point(p) for p in targets]
        request: dict[str, Any] = {
            "sources": source_points,
            "targets": target_points,
            "profile": profile,
        }
        request.update(
            _without_none(
                {
                    "overlays": list(overlays) if overlays is not None else None,
                    "options": dict(options) if options is not None else None,
                    "departureAtMs": departure_at_ms,
                }
            )
        )
        request.update(extra)
        return self.matrix(request, timeout=timeout, cancel=cancel)

    def nearest_points(
        self,
        source: PointLike,
        targets: Iterable[PointLike],
        k: int = 1,
        profile: str = "wheeled",
        *,
        direction: str = "from_source",
        overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> NearestResult:
        """The ``k`` targets cheapest to reach from ``source`` (``direction=
        "to_source"``: cheapest to reach it from), cheapest first."""
        request: dict[str, Any] = {
            "source": point(source),
            "targets": [point(p) for p in targets],
            "k": k,
            "profile": profile,
            "direction": direction,
        }
        request.update(
            _without_none(
                {
                    "overlays": list(overlays) if overlays is not None else None,
                    "options": dict(options) if options is not None else None,
                }
            )
        )
        request.update(extra)
        return self.nearest(request, timeout=timeout, cancel=cancel)

    def trip_points(
        self,
        stops: Iterable[PointLike],
        profile: str = "wheeled",
        *,
        start: str = "first",
        end: str = "last",
        metric: str = "cost",
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> OptimizeTripResult:
        """The cheapest order to visit ``stops`` (at most 12). ``start`` is
        ``"first"`` or ``"any"``; ``end`` is ``"last"``, ``"any"`` or
        ``"return_to_start"``."""
        request: dict[str, Any] = {
            "stops": [point(p) for p in stops],
            "profile": profile,
            "start": start,
            "end": end,
            "metric": metric,
        }
        request.update(extra)
        return self.trip(request, timeout=timeout, cancel=cancel)

    def isochrone_point(
        self,
        origin: PointLike,
        minutes: Iterable[float] | None = None,
        profile: str = "on_foot",
        *,
        distances_m: Iterable[float] | None = None,
        direction: str = "forward",
        polygons: bool | Mapping[str, Any] = True,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> IsochroneResult:
        """What is reachable from ``origin`` within each of ``minutes`` (time
        contours) and ``distances_m`` (distance contours); at most 16
        contours. ``direction="reverse"`` measures travel to the origin.
        ``polygons`` draws each contour as a GeoJSON MultiPolygon (``True``,
        or the polygon options: ``resolutionM``, ``spreadM``, ``denoise``)."""
        contours = [
            {"contour": float(m) * 60.0, "metric": "time_seconds"} for m in (minutes or [])
        ] + [{"contour": float(d), "metric": "distance_m"} for d in (distances_m or [])]
        if not contours:
            raise InvalidRequestError("give minutes or distances_m", "invalid_argument")
        request: dict[str, Any] = {
            "origin": point(origin),
            "profile": profile,
            "contours": contours,
            "direction": direction,
        }
        if polygons:
            request["polygons"] = dict(polygons) if isinstance(polygons, Mapping) else {}
        request.update(
            _without_none(
                {
                    "overlays": list(overlays) if overlays is not None else None,
                    "options": dict(options) if options is not None else None,
                }
            )
        )
        request.update(extra)
        return self.isochrone(request, timeout=timeout, cancel=cancel)

    def snap_point(
        self,
        at: PointLike,
        profile: str = "wheeled",
        *,
        max_distance_m: int | None = None,
        candidate_limit: int | None = None,
        **extra: Any,
    ) -> SnapResult:
        """The road positions near ``at`` that ``profile`` may use, best
        first."""
        request: dict[str, Any] = {"point": point(at), "profile": profile}
        request.update(
            _without_none({"maxDistanceM": max_distance_m, "candidateLimit": candidate_limit})
        )
        request.update(extra)
        return self.snap(request)

    def match_points(
        self,
        points: Iterable[PointLike],
        profile: str = "wheeled",
        *,
        times_ms: Iterable[int | None] | None = None,
        accuracies_m: Iterable[float | None] | None = None,
        options: Mapping[str, Any] | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> MapMatchResult:
        """Matches a GPS trace, ``points`` in order, onto the roads.
        ``times_ms`` are the samples' Unix times in milliseconds and
        ``accuracies_m`` their accuracy radii, if known."""
        positions = [point(p) for p in points]
        times = list(times_ms) if times_ms is not None else [None] * len(positions)
        accuracies = list(accuracies_m) if accuracies_m is not None else [None] * len(positions)
        if len(times) != len(positions) or len(accuracies) != len(positions):
            raise InvalidRequestError(
                "times_ms and accuracies_m must have one value per point",
                "invalid_argument",
            )
        samples = [
            _without_none({"position": p, "sampledAtMs": t, "accuracyMeters": a})
            for p, t, a in zip(positions, times, accuracies)
        ]
        request: dict[str, Any] = {"samples": samples, "profile": profile}
        if options is not None:
            request["options"] = dict(options)
        request.update(extra)
        return self.match(request, timeout=timeout, cancel=cancel)

    # Hazard scenarios: the base query without and with `overlays` (a flood
    # extent, a fire perimeter, closed bridges). `wayfarer.geo.to_overlays`
    # turns a GeoDataFrame of polygons, lines or points into overlays.

    def _scenario(
        self,
        base: dict[str, Any],
        overlays: Sequence[Mapping[str, Any]] | None,
        overlay_sets: Sequence[Mapping[str, Any]] | None,
        only_changed: bool,
        min_change_s: float | None,
        timeout: float | None,
        cancel: CancelToken | None,
        extra: Mapping[str, Any],
        points_of_interest: Iterable[PointLike] | None = None,
    ) -> ScenarioWorkflowResult:
        request: dict[str, Any] = {"base": base}
        request.update(
            _without_none(
                {
                    "overlays": list(overlays) if overlays else None,
                    "overlaySets": list(overlay_sets) if overlay_sets else None,
                    "pointsOfInterest": (
                        [point(p) for p in points_of_interest]
                        if points_of_interest is not None
                        else None
                    ),
                    "onlyChanged": True if only_changed else None,
                    "minChangeS": min_change_s,
                }
            )
        )
        request.update(extra)
        return self.scenario(request, timeout=timeout, cancel=cancel)

    def scenario_nearest_points(
        self,
        places: Iterable[PointLike],
        facilities: Iterable[PointLike],
        overlays: Sequence[Mapping[str, Any]] | None = None,
        k: int = 1,
        profile: str = "wheeled",
        *,
        direction: str = "from_source",
        overlay_sets: Sequence[Mapping[str, Any]] | None = None,
        only_changed: bool = False,
        min_change_s: float | None = None,
        base_overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        departure_at_ms: int | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> ScenarioWorkflowResult:
        """Each place's ``k`` nearest facilities (by route cost) without and
        with ``overlays``: per place the facilities before and after, the
        ``extraS`` to the nearest one, whether it changed, and a status
        (``unchanged``, ``slower``, ``faster``, ``cut_off``, ``reconnected``,
        ``unreachable``), under ``result["nearest"]``.

        ``direction="to_source"`` measures travel from the facilities to each
        place (ambulance stations to villages). ``overlay_sets`` are overlay
        set documents (``schema/overlay-set.json``) whose items join the
        scenario. ``base_overlays`` hold in both runs (the roads already
        closed). A change below ``min_change_s`` (default 1 s) counts as
        unchanged; ``only_changed`` leaves the unchanged places out (the
        summary still counts them). At most ``MAX_MATRIX_CELLS`` places by
        facilities.
        """
        base: dict[str, Any] = {
            "places": [point(p) for p in places],
            "facilities": [point(p) for p in facilities],
            "k": k,
            "profile": profile,
            "direction": direction,
        }
        base.update(
            _without_none(
                {
                    "overlays": list(base_overlays) if base_overlays else None,
                    "options": dict(options) if options is not None else None,
                    "departureAtMs": departure_at_ms,
                }
            )
        )
        return self._scenario(
            {"nearest": base},
            overlays,
            overlay_sets,
            only_changed,
            min_change_s,
            timeout,
            cancel,
            extra,
        )

    def scenario_matrix_points(
        self,
        sources: Iterable[PointLike],
        targets: Iterable[PointLike] | None = None,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        profile: str = "wheeled",
        *,
        overlay_sets: Sequence[Mapping[str, Any]] | None = None,
        only_changed: bool = False,
        min_change_s: float | None = None,
        base_overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        departure_at_ms: int | None = None,
        include_edge_ids: bool | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> ScenarioWorkflowResult:
        """The matrix from every source to every target (``targets``
        defaults to ``sources``) without and with ``overlays``: per cell the
        travel before and after, the deltas and a status, and a summary,
        under ``result["matrix"]``. ``include_edge_ids=False`` leaves the
        cells' paths (``edgeIds``) out. The other keywords are as for
        :meth:`scenario_nearest_points`."""
        source_points = [point(p) for p in sources]
        target_points = source_points if targets is None else [point(p) for p in targets]
        base: dict[str, Any] = {
            "sources": source_points,
            "targets": target_points,
            "profile": profile,
        }
        base.update(
            _without_none(
                {
                    "overlays": list(base_overlays) if base_overlays else None,
                    "options": dict(options) if options is not None else None,
                    "departureAtMs": departure_at_ms,
                    "includeEdgeIds": include_edge_ids,
                }
            )
        )
        return self._scenario(
            {"matrix": base},
            overlays,
            overlay_sets,
            only_changed,
            min_change_s,
            timeout,
            cancel,
            extra,
        )

    def scenario_isochrone_point(
        self,
        origin: PointLike,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        minutes: Iterable[float] | None = None,
        profile: str = "on_foot",
        *,
        distances_m: Iterable[float] | None = None,
        direction: str = "forward",
        polygons: bool | Mapping[str, Any] = True,
        points_of_interest: Iterable[PointLike] | None = None,
        overlay_sets: Sequence[Mapping[str, Any]] | None = None,
        min_change_s: float | None = None,
        base_overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        include_edge_ids: bool | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> ScenarioWorkflowResult:
        """The isochrone around ``origin`` without and with ``overlays``:
        per contour the roads lost and gained, the area before, after, lost
        and gained in m² and (with ``polygons``) the lost and gained parts as
        GeoJSON MultiPolygons, under ``result["isochrone"]``.
        ``points_of_interest`` (care homes, schools) are each reported per
        contour as still reached, ``cut_off``, ``reconnected`` or never
        reached. ``minutes``, ``distances_m``, ``direction`` and
        ``polygons`` are as for :meth:`isochrone_point`;
        ``include_edge_ids=False`` leaves the edge lists out."""
        contours = [
            {"contour": float(m) * 60.0, "metric": "time_seconds"} for m in (minutes or [])
        ] + [{"contour": float(d), "metric": "distance_m"} for d in (distances_m or [])]
        if not contours:
            raise InvalidRequestError("give minutes or distances_m", "invalid_argument")
        base: dict[str, Any] = {
            "origin": point(origin),
            "profile": profile,
            "contours": contours,
            "direction": direction,
        }
        if isinstance(polygons, Mapping):
            base["polygons"] = dict(polygons)
        elif polygons:
            base["polygons"] = {}
        base.update(
            _without_none(
                {
                    "overlays": list(base_overlays) if base_overlays else None,
                    "options": dict(options) if options is not None else None,
                    "includeEdgeIds": include_edge_ids,
                }
            )
        )
        return self._scenario(
            {"isochrone": base},
            overlays,
            overlay_sets,
            False,
            min_change_s,
            timeout,
            cancel,
            extra,
            points_of_interest=points_of_interest,
        )

    def criticality_points(
        self,
        places: Iterable[PointLike] | None = None,
        facilities: Iterable[PointLike] | None = None,
        profile: str = "wheeled",
        *,
        origins: Iterable[PointLike] | None = None,
        destinations: Iterable[PointLike] | None = None,
        direction: str = "from_source",
        kinds: Sequence[str] | None = None,
        bbox: Sequence[float] | None = None,
        edges: Iterable[int] | None = None,
        osm_way_ids: Iterable[int] | None = None,
        geometries: Sequence[Mapping[str, Any]] | None = None,
        candidates: Mapping[str, Any] | None = None,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        overlay_sets: Sequence[Mapping[str, Any]] | None = None,
        rank_by: str | None = None,
        limit: int | None = None,
        max_candidates: int | None = None,
        time_budget_s: float | None = None,
        min_change_s: float | None = None,
        options: Mapping[str, Any] | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> CriticalityWorkflowResult:
        """Closes candidate roads one at a time and ranks them by what each
        closure costs a set of trips: each of ``places`` to its nearest of
        ``facilities``, or (``origins`` and ``destinations`` instead) every
        origin to every destination.

        Candidates: ``kinds`` (``"bridge"``, ``"tunnel"``, ``"ford"``) inside
        ``bbox`` (``(min_lng, min_lat, max_lng, max_lat)``, the order of
        GeoPandas' ``total_bounds``; default: the trips' points with about
        2 km around them), ``edges`` (package edge ids), ``osm_way_ids`` and
        ``geometries`` (``{"geometryKind", "points", "projectionDistanceM",
        "id"}``), or a whole ``candidates`` object. With none of these, every
        bridge around the trips.

        ``overlays`` and ``overlay_sets`` are standing conditions (a flood
        already in), applied to the baseline and every candidate's run.
        ``rank_by`` is ``"cut_off"`` (the default), ``"total_extra_time"`` or
        ``"worst_extra_time"``; ``limit`` keeps the top ones.
        ``time_budget_s``, ``timeout`` and ``cancel`` stop the scan with the
        candidates evaluated so far (``result["complete"]`` is then false).
        """
        trip_points: list[dict[str, float]] = []
        request: dict[str, Any] = {"profile": profile}
        if origins is not None or destinations is not None:
            if places is not None or facilities is not None:
                raise InvalidRequestError(
                    "give places and facilities, or origins and destinations, not both",
                    "invalid_argument",
                )
            request["origins"] = [point(p) for p in origins or []]
            request["destinations"] = [point(p) for p in destinations or []]
            trip_points = request["origins"] + request["destinations"]
        else:
            request["places"] = [point(p) for p in places or []]
            request["facilities"] = [point(p) for p in facilities or []]
            request["direction"] = direction
            trip_points = request["places"] + request["facilities"]
        if candidates is not None:
            chosen: dict[str, Any] = dict(candidates)
        else:
            chosen = _without_none(
                {
                    "edges": list(edges) if edges is not None else None,
                    "osmWayIds": list(osm_way_ids) if osm_way_ids is not None else None,
                    "geometries": list(geometries) if geometries is not None else None,
                }
            )
            if kinds is not None or bbox is not None or not chosen:
                box = _bounds(bbox) if bbox is not None else _bounds_around(trip_points)
                if box is not None:
                    chosen["auto"] = {"bbox": box, "kinds": list(kinds or ["bridge"])}
        request["candidates"] = chosen
        request.update(
            _without_none(
                {
                    "overlays": list(overlays) if overlays else None,
                    "overlaySets": list(overlay_sets) if overlay_sets else None,
                    "rankBy": rank_by,
                    "limit": limit,
                    "maxCandidates": max_candidates,
                    "timeBudgetMs": (
                        int(round(time_budget_s * 1000)) if time_budget_s is not None else None
                    ),
                    "minChangeS": min_change_s,
                    "options": dict(options) if options is not None else None,
                }
            )
        )
        request.update(extra)
        return self.criticality(request, timeout=timeout, cancel=cancel)


#: Degrees added around the trips' points for the default box of automatic
#: criticality candidates: about 2 km.
TRIP_MARGIN_DEG = 0.02


def _bounds(bbox: Sequence[float]) -> dict[str, float]:
    """A ``(min_lng, min_lat, max_lng, max_lat)`` box as the engine's."""
    min_lng, min_lat, max_lng, max_lat = (float(v) for v in bbox)
    return {"minLat": min_lat, "minLng": min_lng, "maxLat": max_lat, "maxLng": max_lng}


def _bounds_around(points: Sequence[Mapping[str, float]]) -> dict[str, float] | None:
    """The box around ``points`` with ``TRIP_MARGIN_DEG`` on every side."""
    if not points:
        return None
    lats = [p["lat"] for p in points]
    lngs = [p["lng"] for p in points]
    return {
        "minLat": max(-90.0, min(lats) - TRIP_MARGIN_DEG),
        "minLng": max(-180.0, min(lngs) - TRIP_MARGIN_DEG),
        "maxLat": min(90.0, max(lats) + TRIP_MARGIN_DEG),
        "maxLng": min(180.0, max(lngs) + TRIP_MARGIN_DEG),
    }


def compile_request(
    request: Mapping[str, Any] | str,
    *,
    progress: Callable[[CompileProgress], object] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> CompileResult:
    """Compiles a ``CompileRequest`` dict (``schema/compile-request.json``),
    as ``wayfarer compile --request`` takes it. See :func:`compile`."""
    return _compile_request(request, progress=progress, timeout=timeout, cancel=cancel)


def compile(
    pbf: StrPath,
    output: StrPath,
    *,
    country: str | None = None,
    graph_id: str | None = None,
    threads: int | None = None,
    memory: str | None = None,
    profiles: Sequence[str] | None = None,
    stored_potentials: Sequence[str] | None = None,
    attribute_groups: Sequence[str] | None = None,
    time_zone: str | None = None,
    terrain: StrPath | None = None,
    scratch_dir: StrPath | None = None,
    progress: Callable[[CompileProgress], object] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> CompileResult:
    """Compiles the OpenStreetMap extract ``pbf`` into the routing package
    ``output``, in this process, and returns the result (path, size, dataset
    hash, versions, counts, build report).

    The keywords are the ``CompileRequest`` fields: ``country`` (ISO code,
    also picks the time zone), ``graph_id`` (default: the file name),
    ``threads`` (default: all cores), ``memory`` (``"standard"`` or
    ``"low"``), ``profiles`` (stored cost columns, default ``["wheeled",
    "on_foot"]``), ``stored_potentials``, ``attribute_groups``
    (``["bicycle", "truck", ...]`` or ``["all"]``), ``time_zone``,
    ``terrain`` (for ``attribute_groups=["elevation"]``) and
    ``scratch_dir``. The package is the same bytes as ``wayfarer compile``
    writes for the same input and options.

    ``progress`` is called on this thread with each new progress dict
    (``stage``, ``stageFraction``, ``overall`` 0 to 1, ``message``); an
    exception it raises cancels the compile. ``timeout`` and ``cancel`` stop
    it, as does Ctrl-C; a stopped compile leaves nothing behind.
    """
    request = _without_none(
        {
            "input": os.fspath(pbf),
            "output": os.fspath(output),
            "country": country,
            "graphId": graph_id,
            "threads": threads,
            "memory": memory,
            "profiles": list(profiles) if profiles is not None else None,
            "storedPotentials": (
                list(stored_potentials) if stored_potentials is not None else None
            ),
            "attributeGroups": (list(attribute_groups) if attribute_groups is not None else None),
            "timeZone": time_zone,
            "terrain": os.fspath(terrain) if terrain is not None else None,
            "scratchDir": os.fspath(scratch_dir) if scratch_dir is not None else None,
        }
    )
    return compile_request(request, progress=progress, timeout=timeout, cancel=cancel)
