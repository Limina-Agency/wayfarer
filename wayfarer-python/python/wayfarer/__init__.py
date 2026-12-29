"""Offline routing in-process: compile an OpenStreetMap extract into a routing
package, then answer route, matrix, nearest, trip, isochrone, map matching,
snap, hazard scenario, criticality, travel-time raster, network export and
search and rescue requests on it, at any time of day and with traffic speeds,
with no server and no network.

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
matrices, nearest facilities, routes, map matching, hazard scenarios,
critical-road scans and travel-time rasters on GeoDataFrames, returns the
road network as GeoDataFrames and reads speed zones as traffic speeds, and
``wayfarer.duckdb`` (``[duckdb]``) registers SQL functions.

Points are WGS 84 latitude and longitude (EPSG:4326). A ``(lat, lng)`` tuple
is latitude first; an object with ``__geo_interface__`` (a shapely Point, a
GeoJSON Point dict) is longitude first, as GeoJSON is.
"""

from __future__ import annotations

import datetime as _dt
import math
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
from ._wayfarer import calibrate_pace_tracks as _calibrate_pace_tracks
from ._wayfarer import compile_request as _compile_request
from ._wayfarer import compile_terrain as _compile_terrain
from ._wayfarer import default_pace_model as _default_pace_model
from ._wayfarer import traffic_speeds_from_text as _traffic_speeds_from_text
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
        AreaIsochroneResult,
        CompileProgress,
        CompileResult,
        CriticalityWorkflowResult,
        IsochroneResult,
        MapMatchResult,
        MatrixResult,
        NearestResult,
        OptimizeTripResult,
        RouteResult,
        SarReachResult,
        ScenarioWorkflowResult,
        SnapResult,
        TravelTimeRasterSummary,
    )

__all__ = [
    "MAX_CRITICALITY_CANDIDATES",
    "MAX_MATRIX_CELLS",
    "MAX_NEAREST_TARGETS",
    "MAX_OVERLAYS",
    "MAX_OVERLAY_POINTS",
    "NETWORK_LAYERS",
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
    "DepartAt",
    "TrafficSpeedsLike",
    "__version__",
    "calibrate_pace",
    "compile",
    "compile_request",
    "compile_terrain",
    "default_pace_model",
    "errors",
    "parse_traffic_speeds",
    "point",
    "raster_array",
    "raster_transform",
    "read_traffic_speeds",
    "verify",
    "versions",
]

#: A point: ``(lat, lng)``, ``{"lat": ..., "lng": ...}``, or an object with a
#: ``__geo_interface__`` Point (longitude first).
PointLike = Union[Sequence[float], Mapping[str, Any], Any]  # noqa: UP007 (an alias evaluated at import on 3.10)

StrPath = Union[str, "os.PathLike[str]"]

#: When a trip leaves: UTC milliseconds, a ``datetime`` (naive: local time in
#: the package's zone) or ISO 8601 text. See :meth:`Engine.departure_ms`.
DepartAt = Union[int, _dt.datetime, str]  # noqa: UP007

#: Traffic speeds: a document (``schema/traffic-speeds.json``) or a JSON or
#: CSV file of one. See :func:`read_traffic_speeds`.
TrafficSpeedsLike = Union[Mapping[str, Any], str, "os.PathLike[str]"]  # noqa: UP007

_EPOCH = _dt.datetime(1970, 1, 1)

#: The layers of a network export, in export order (``"all"`` names them all).
NETWORK_LAYERS = ("edges", "components", "unreachable", "restrictions")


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


def _utc_offset_s(options: Mapping[str, Any] | None) -> int | None:
    """The request's own offset from UTC (``options["utcOffsetS"]``)."""
    return None if options is None else options.get("utcOffsetS")


class Engine(_NativeEngine):
    """An open routing package and the engine over it.

    ``Engine(path, *, memory_profile="desktop", memory_budget_bytes=None,
    matrix_preparation_bytes=None, trust_token=None, warm_up=False)`` opens
    the package (memory-mapped, so cheap). A large matrix prepares itself
    where that is faster, in at most ``matrix_preparation_bytes`` of memory
    (2 GiB on ``"desktop"``, none on ``"mobile"``; 0: never). Each request method takes the request as a dict (or JSON text)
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
        depart_at: DepartAt | None = None,
        leg_departures: Sequence[DepartAt | None] | None = None,
        traffic_speeds: TrafficSpeedsLike | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> RouteResult:
        """Routes through ``points`` (two or more) in order.

        ``alternatives`` asks for that many alternative routes;
        ``geometry_format`` is ``"points"`` (the default), ``"polyline6"`` or
        ``"geojson"``; ``include`` names optional parts (``"segments"``,
        ``"legs"``, ...); ``overlays`` are closures and other overlays;
        ``options`` is the request's ``options`` object. ``depart_at`` is when
        the trip leaves (see :meth:`departure_ms`) and ``traffic_speeds`` a
        traffic speeds document or file (see :func:`read_traffic_speeds`).
        ``leg_departures`` has a time per leg (one fewer than the points):
        each leg is then evaluated when it leaves, at its time or on the
        previous leg's arrival if that is later or it is ``None``, and the
        result has ``legTimes``.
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
        self._timing(request, depart_at, traffic_speeds)
        if leg_departures is not None:
            offset = _utc_offset_s(request.get("options"))
            request["legDeparturesAtMs"] = [
                None if at is None else self.departure_ms(at, offset) for at in leg_departures
            ]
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
        depart_at: DepartAt | None = None,
        traffic_speeds: TrafficSpeedsLike | None = None,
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
        self._timing(request, depart_at, traffic_speeds)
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
        depart_at: DepartAt | None = None,
        traffic_speeds: TrafficSpeedsLike | None = None,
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
        self._timing(request, depart_at, traffic_speeds)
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
        depart_at: DepartAt | None = None,
        traffic_speeds: TrafficSpeedsLike | None = None,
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
        self._timing(request, depart_at, traffic_speeds)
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
        depart_at: DepartAt | None = None,
        traffic_speeds: TrafficSpeedsLike | None = None,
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
        self._timing(request, depart_at, traffic_speeds)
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

    # Time of day and traffic speeds. Every keyword form takes `depart_at`
    # (when the trip leaves) and `traffic_speeds` (a document, or a JSON or
    # CSV file of one); the engine binds a document to the package once and
    # reuses it for the requests that carry it.

    def departure_ms(self, when: DepartAt, utc_offset_s: int | None = None) -> int:
        """``when`` as a request's ``departureAtMs`` (UTC milliseconds).

        Takes UTC milliseconds (an ``int``, as they are), a timezone-aware
        ``datetime`` (that instant), a naive ``datetime`` (wall-clock time in
        the package's time zone, daylight saving included: "Tuesday 08:00
        local"), or ISO 8601 text, read the same way (``"2026-12-08T08:00"``
        is local, ``"2026-12-08T07:00Z"`` and ``"...+01:00"`` are instants),
        as ``wayfarer route --depart-at`` reads it. With ``utc_offset_s``
        (a request's ``options["utcOffsetS"]``, seconds east of UTC) local
        time is at that offset instead of in the package's zone.
        """
        if isinstance(when, bool):
            raise InvalidRequestError("depart_at: expected a time, not a bool", "invalid_argument")
        if isinstance(when, int):
            return when
        if isinstance(when, str):
            text = when.strip().replace(" ", "T", 1)
            if text.endswith(("Z", "z")):
                text = text[:-1] + "+00:00"
            try:
                when = _dt.datetime.fromisoformat(text)
            except ValueError:
                raise InvalidRequestError(
                    f"depart_at: {when!r} is not an ISO 8601 time (2026-12-08T08:00 local, "
                    "or with Z or an offset such as +01:00)",
                    "invalid_argument",
                ) from None
        if isinstance(when, _dt.datetime):
            if when.tzinfo is not None and when.utcoffset() is not None:
                return int(round(when.timestamp() * 1000))
            local_ms = (when - _EPOCH) // _dt.timedelta(milliseconds=1)
            if utc_offset_s is not None:
                return int(local_ms) - utc_offset_s * 1000
            return self.utc_ms_from_local_ms(int(local_ms))
        raise InvalidRequestError(
            f"depart_at: expected an int, datetime or ISO 8601 text, not {type(when).__name__}",
            "invalid_argument",
        )

    def bind_traffic_speeds(self, speeds: TrafficSpeedsLike) -> dict[str, Any]:
        """Binds a traffic speeds document (a dict, or a JSON or CSV file:
        see :func:`read_traffic_speeds`) to this package, once: requests
        that carry the same document as ``trafficSpeeds`` (or
        ``traffic_speeds=``) reuse the binding. Returns what binding found:
        ``complete`` is false when a rule's edge ids, OSM ways or geometry
        selected nothing (each rule's ``unresolvedEdgeIds``,
        ``unresolvedOsmWayIds`` and ``datasetMismatch`` say why)."""
        return super().bind_traffic_speeds(_traffic_document(speeds))

    def _timing(
        self,
        request: dict[str, Any],
        depart_at: DepartAt | None,
        traffic_speeds: TrafficSpeedsLike | None,
    ) -> None:
        """Puts ``depart_at`` (as ``departureAtMs``) and ``traffic_speeds``
        (as ``trafficSpeeds``) into ``request``."""
        if depart_at is not None:
            if request.get("departureAtMs") is not None:
                raise InvalidRequestError(
                    "give depart_at or departure_at_ms, not both", "invalid_argument"
                )
            request["departureAtMs"] = self.departure_ms(
                depart_at, _utc_offset_s(request.get("options"))
            )
        if traffic_speeds is not None:
            request["trafficSpeeds"] = _traffic_document(traffic_speeds)

    def area_isochrone_points(
        self,
        area: Iterable[PointLike] | Any,
        minutes: Iterable[float] | None = None,
        profile: str = "on_foot",
        *,
        distances_m: Iterable[float] | None = None,
        direction: str = "forward",
        polygons: bool | Mapping[str, Any] = True,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        depart_at: DepartAt | None = None,
        traffic_speeds: TrafficSpeedsLike | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> AreaIsochroneResult:
        """What is reachable from anywhere in ``area`` (a park, a district)
        within each contour, as :meth:`isochrone_point` for a point.
        ``area`` is its ring of points (``(lat, lng)`` pairs or mappings), or
        a polygon with ``__geo_interface__`` (a shapely Polygon, a GeoJSON
        Polygon dict: its exterior ring). ``direction="reverse"`` measures
        travel to the area ("from where can people reach this park")."""
        request: dict[str, Any] = {
            "area": _ring(area),
            "profile": profile,
            "contours": _contours(minutes, distances_m),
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
        self._timing(request, depart_at, traffic_speeds)
        request.update(extra)
        return self.area_isochrone(request, timeout=timeout, cancel=cancel)

    def raster_points(
        self,
        facilities: Iterable[PointLike],
        max_minutes: float,
        bbox: Sequence[float],
        profile: str = "wheeled",
        *,
        cell_arcsec: float = 3.0,
        bands: Sequence[str] | None = None,
        direction: str = "forward",
        facility_ids: Iterable[int] | None = None,
        time_unit: str | None = None,
        off_road: Mapping[str, Any] | None = None,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        depart_at: DepartAt | None = None,
        max_cells: int | None = None,
        path: StrPath | None = None,
        terrain: StrPath | None = None,
        compress: bool = True,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> TravelTimeRasterSummary:
        """A travel-time raster: minutes to the nearest of ``facilities`` for
        every cell of ``bbox`` (``(min_lng, min_lat, max_lng, max_lat)``),
        over the roads and the ground between them, as ``wayfarer raster``
        computes it (``docs/travel-time-rasters.md``).

        ``cell_arcsec`` is the cell size on the global arc-second lattice
        (1 is about 31 m north-south, 3 about 93 m). ``bands`` are
        ``"time"`` (the default), ``"road_distance"`` and ``"facility"`` (an
        allocation raster: the id of the nearest facility, ``facility_ids``
        or each one's index). ``direction="reverse"`` measures travel to the
        nearest facility. ``off_road`` prices the walk between a cell and
        the road (``maxDistanceM``, ``paceMps``, ``factor``); ``terrain`` (a
        terrain file, :func:`compile_terrain`) walks it over the ground.

        With ``path``, writes a GeoTIFF there and returns the summary;
        without, the summary carries the cells under ``samples``:
        :func:`raster_array` makes them a NumPy array.
        """
        points = [point(p) for p in facilities]
        ids = list(facility_ids) if facility_ids is not None else None
        if ids is not None and len(ids) != len(points):
            raise InvalidRequestError(
                "facility_ids must have one id per facility", "invalid_argument"
            )
        request: dict[str, Any] = {
            "facilities": [
                {"point": p, **({"id": int(ids[i])} if ids is not None else {})}
                for i, p in enumerate(points)
            ],
            "profile": profile,
            "maxTimeS": float(max_minutes) * 60.0,
            "grid": {"bbox": [float(v) for v in bbox], "cellArcSeconds": float(cell_arcsec)},
            "direction": direction,
        }
        request.update(
            _without_none(
                {
                    "bands": list(bands) if bands is not None else None,
                    "timeUnit": time_unit,
                    "offRoad": dict(off_road) if off_road is not None else None,
                    "overlays": list(overlays) if overlays is not None else None,
                    "options": dict(options) if options is not None else None,
                    "maxCells": max_cells,
                }
            )
        )
        self._timing(request, depart_at, None)
        request.update(extra)
        return self.travel_time_raster(
            request,
            path=os.fspath(path) if path is not None else None,
            terrain=os.fspath(terrain) if terrain is not None else None,
            compress=compress,
            timeout=timeout,
            cancel=cancel,
        )

    def network_layers(
        self,
        layers: str | Sequence[str] = "edges",
        *,
        profiles: Sequence[str] | None = None,
        bbox: Sequence[float] | None = None,
        costing: Mapping[str, Any] | None = None,
        path: StrPath | None = None,
        format: str | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
    ) -> dict[str, Any]:
        """The package's road network as GIS layers, as ``wayfarer export``
        writes them (``docs/network-export.md``): ``"edges"`` (every edge
        with its road class, names, flags and each profile's access,
        one-way, speed, time and cost), ``"components"`` (islands per
        profile), ``"unreachable"`` (edges a profile can enter but not
        leave, or the reverse), ``"restrictions"`` (turn restrictions,
        flagged where they look inconsistent), or ``"all"``.

        ``profiles`` defaults to every profile the package routes; ``bbox``
        (``(min_lng, min_lat, max_lng, max_lat)``) keeps what lies in it;
        ``costing`` is a route request's ``costing``. With ``path``, streams
        the features to the file (``format`` ``"geojson"``,
        ``"geojsonseq"``, ``"geojsonl"`` or ``"csv"``, by default from the
        extension; several layers each to ``path`` with ``-<layer>`` added)
        and returns the summary. Without, returns the summary with the
        features as a GeoJSON FeatureCollection under ``"collection"``;
        ``wayfarer.geo.network`` makes it a GeoDataFrame.
        """
        names = [layers] if isinstance(layers, str) else list(layers)
        if "all" in names:
            names = list(NETWORK_LAYERS)
        request: dict[str, Any] = _without_none(
            {
                "layers": names,
                "profiles": list(profiles) if profiles is not None else None,
                "bbox": [float(v) for v in bbox] if bbox is not None else None,
                "costing": dict(costing) if costing is not None else None,
                "path": os.fspath(path) if path is not None else None,
                "format": format,
            }
        )
        return self.export_network(request, timeout=timeout, cancel=cancel)

    def sar_reach_point(
        self,
        last_known: PointLike,
        hours: float | None = None,
        profile: str = "on_foot",
        *,
        uncertainty_m: float | None = None,
        last_seen: DepartAt | None = None,
        at: DepartAt | None = None,
        pace: Mapping[str, Any] | None = None,
        polygons: bool | Mapping[str, Any] = False,
        max_edges: int | None = None,
        overlays: Sequence[Mapping[str, Any]] | None = None,
        options: Mapping[str, Any] | None = None,
        timeout: float | None = None,
        cancel: CancelToken | None = None,
        **extra: Any,
    ) -> SarReachResult:
        """Where a missing person last seen at ``last_known`` could be: give
        ``hours`` since they were last seen, or ``last_seen`` and ``at``
        (times as :meth:`departure_ms` takes them). ``pace`` is a walking
        pace model (:func:`calibrate_pace` fits one to a team's tracks);
        ``polygons`` draws each person's reach as a MultiPolygon. Needs a
        package compiled with SAR data (``info()["sar"]``)."""
        if hours is None and (last_seen is None or at is None):
            raise InvalidRequestError("give hours, or last_seen and at", "invalid_argument")
        request: dict[str, Any] = {"lastKnown": point(last_known), "profile": profile}
        if polygons:
            request["polygons"] = dict(polygons) if isinstance(polygons, Mapping) else {}
        request.update(
            _without_none(
                {
                    "elapsedS": float(hours) * 3600.0 if hours is not None else None,
                    "lastSeenAtMs": self.departure_ms(last_seen) if last_seen is not None else None,
                    "atMs": self.departure_ms(at) if at is not None else None,
                    "uncertaintyM": uncertainty_m,
                    "pace": dict(pace) if pace is not None else None,
                    "maxEdges": max_edges,
                    "overlays": list(overlays) if overlays is not None else None,
                    "options": dict(options) if options is not None else None,
                }
            )
        )
        request.update(extra)
        return self.sar_reach(request, timeout=timeout, cancel=cancel)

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
    pbf: StrPath | Sequence[StrPath],
    output: StrPath,
    *,
    clip: StrPath | None = None,
    country: str | None = None,
    graph_id: str | None = None,
    threads: int | None = None,
    memory: str | None = None,
    profiles: Sequence[str] | None = None,
    stored_potentials: Sequence[str] | None = None,
    stored_turn_metrics: Sequence[str] | None = None,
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

    ``pbf`` can be several extracts, for an area across their borders: the
    newest is used where they overlap, and the package has one country and
    time zone. ``clip`` is a GeoJSON file of polygons (EPSG:4326): only the
    roads with a node inside are compiled, each whole. What to know about
    the extracts, such as dates far apart, is in the result's
    ``inputWarnings``, if anything.

    The keywords are the ``CompileRequest`` fields: ``country`` (ISO code,
    also picks the time zone), ``graph_id`` (default: the file name),
    ``threads`` (default: all cores), ``memory`` (``"standard"`` or
    ``"low"``), ``profiles`` (stored cost columns, default ``["wheeled",
    "on_foot"]``), ``stored_potentials``, ``stored_turn_metrics``
    (profiles, for fast large matrices and long walks), ``attribute_groups``
    (``["bicycle", "truck", ...]`` or ``["all"]``), ``time_zone``,
    ``terrain`` (for ``attribute_groups=["elevation"]``) and
    ``scratch_dir``. The package is the same bytes as ``wayfarer compile``
    writes for the same input and options.

    ``progress`` is called on this thread with each new progress dict
    (``stage``, ``stageFraction``, ``overall`` 0 to 1, ``message``); an
    exception it raises cancels the compile. ``timeout`` and ``cancel`` stop
    it, as does Ctrl-C; a stopped compile leaves nothing behind.
    """
    inputs = [pbf] if isinstance(pbf, (str, os.PathLike)) else list(pbf)
    if not inputs:
        raise ValueError("compile needs at least one extract")
    additional = [os.fspath(path) for path in inputs[1:]]
    request = _without_none(
        {
            "input": os.fspath(inputs[0]),
            "additionalInputs": additional or None,
            "clip": os.fspath(clip) if clip is not None else None,
            "output": os.fspath(output),
            "country": country,
            "graphId": graph_id,
            "threads": threads,
            "memory": memory,
            "profiles": list(profiles) if profiles is not None else None,
            "storedPotentials": (
                list(stored_potentials) if stored_potentials is not None else None
            ),
            "storedTurnMetrics": (
                list(stored_turn_metrics) if stored_turn_metrics is not None else None
            ),
            "attributeGroups": (list(attribute_groups) if attribute_groups is not None else None),
            "timeZone": time_zone,
            "terrain": os.fspath(terrain) if terrain is not None else None,
            "scratchDir": os.fspath(scratch_dir) if scratch_dir is not None else None,
        }
    )
    return compile_request(request, progress=progress, timeout=timeout, cancel=cancel)


# ---------------------------------------------------------------------------
# Traffic speeds


def read_traffic_speeds(path: StrPath) -> dict[str, Any]:
    """Reads a traffic speeds document (``docs/time-of-day.md``): a ``.json``
    file as JSON (``schema/traffic-speeds.json``), a ``.csv`` file as a CSV
    of rules, any other name by its first character, as ``wayfarer route
    --speeds`` does. Returns the document as a dict, for a request's
    ``trafficSpeeds``, a keyword form's ``traffic_speeds`` or
    :meth:`Engine.bind_traffic_speeds`. ``wayfarer.geo.to_traffic_speeds``
    makes one from a layer of speed zones."""
    with open(os.fspath(path), encoding="utf-8") as file:
        text = file.read()
    suffix = os.path.splitext(os.fspath(path))[1].lower()
    csv = {".csv": True, ".json": False}.get(suffix)
    return parse_traffic_speeds(text, csv=csv)


def parse_traffic_speeds(text: str, *, csv: bool | None = None) -> dict[str, Any]:
    """A traffic speeds document from its text: JSON, or a CSV of rules
    (``csv=None``: CSV unless the text starts with ``{``). Raises
    :class:`InvalidRequestError` (code ``invalid_traffic_speeds``) for a
    document the engine would refuse."""
    return _traffic_speeds_from_text(text, csv=csv)


def _traffic_document(speeds: TrafficSpeedsLike) -> Mapping[str, Any]:
    """A ``traffic_speeds`` argument as a document: a mapping as it is, a
    path read with :func:`read_traffic_speeds`."""
    if isinstance(speeds, Mapping):
        return speeds
    if isinstance(speeds, (str, os.PathLike)):
        return read_traffic_speeds(speeds)
    raise InvalidRequestError(
        f"traffic_speeds: expected a document or a file, not {type(speeds).__name__}",
        "invalid_argument",
    )


# ---------------------------------------------------------------------------
# Travel-time rasters


def raster_array(result: Mapping[str, Any], *, nodata: float | None = math.nan) -> Any:
    """The cells of an in-memory raster (:meth:`Engine.raster_points` or
    :meth:`Engine.travel_time_raster` without ``path``) as a NumPy array of
    shape ``(bands, height, width)``, row 0 the northernmost, in the order
    of ``result["bands"]``. Nodata cells become ``nodata`` (NaN by
    default; ``None`` keeps the raster's own nodata value, and the
    ``float32``/``uint32`` type). Needs NumPy.

    The cells are on WGS 84 (EPSG:4326): ``raster_transform`` gives the
    affine transform for rasterio or xarray.
    """
    import numpy as np

    samples = result.get("samples")
    if samples is None:
        raise InvalidRequestError(
            "the raster has no samples: it was written to a file (path=...)", "invalid_argument"
        )
    dtype = "<u4" if result.get("sampleFormat") == "uint32" else "<f4"
    bands = len(result["bands"])
    values: Any = np.frombuffer(samples, dtype=dtype).reshape(
        int(result["height"]), int(result["width"]), bands
    )
    values = np.ascontiguousarray(values.transpose(2, 0, 1))
    if nodata is None:
        return values
    out = values.astype(np.float64 if dtype == "<u4" else np.float32)
    out[values == np.asarray(result["nodata"]).astype(values.dtype)] = nodata
    return out


def raster_transform(result: Mapping[str, Any]) -> tuple[float, float, float, float, float, float]:
    """A raster's affine transform ``(a, b, c, d, e, f)`` in rasterio's
    order: ``x = a * col + b * row + c``, ``y = d * col + e * row + f``
    (``rasterio.Affine(*raster_transform(result))``). GDAL's geotransform
    is ``(c, a, b, f, d, e)``."""
    min_lng, _min_lat, _max_lng, max_lat = result["bbox"]
    cell = float(result["cellArcSeconds"]) / 3600.0
    return (cell, 0.0, float(min_lng), 0.0, -cell, float(max_lat))


# ---------------------------------------------------------------------------
# Walking pace


def default_pace_model() -> dict[str, Any]:
    """The built-in walking pace model (``wayfarer pace default``): the
    slope curve, trail factors and time percentiles SAR reach predictions
    use by default."""
    return _default_pace_model()


def calibrate_pace(
    gpx: StrPath | Iterable[StrPath] = (),
    *,
    tracks: Iterable[Iterable[tuple[float, float, float | None, int]]] = (),
    base: Mapping[str, Any] | None = None,
    label: str = "",
    trail: str = "unknown",
    refit_curve: bool = True,
    prior_segments: int | None = None,
    min_tracks_for_spread: int | None = None,
) -> dict[str, Any]:
    """Fits a walking pace model to a team's GPS tracks, as ``wayfarer pace
    calibrate`` does: ``gpx`` are GPX files (each timestamped
    ``<trkseg>`` is a track) and ``tracks`` lists of ``(lat, lng,
    elevation_m or None, unix_ms)``. ``base`` is the model to start from
    (the built-in one by default), ``label`` a name stored in the model,
    ``trail`` what the tracks were walked on (``paved``, ``track``,
    ``path``, ``mountain_path``, ``alpine_path``, ``steps`` or
    ``unknown``); ``refit_curve=False`` scales the flat speed only.

    Returns ``{"model", "report"}``; pass the model as a SAR reach
    request's ``pace``. Too little walking raises
    :class:`InvalidRequestError` with code ``not_enough_data`` and the
    report in ``error.details["report"]``.
    """
    paths = [gpx] if isinstance(gpx, (str, os.PathLike)) else list(gpx)
    texts = []
    for path in paths:
        with open(os.fspath(path), encoding="utf-8") as file:
            texts.append(file.read())
    return _calibrate_pace_tracks(
        texts,
        [
            [(float(a), float(b), None if c is None else float(c), int(d)) for a, b, c, d in t]
            for t in tracks
        ],
        base=base,
        label=label,
        trail=trail,
        refit_curve=refit_curve,
        prior_segments=prior_segments,
        min_tracks_for_spread=min_tracks_for_spread,
    )


# ---------------------------------------------------------------------------
# Terrain


def compile_terrain(
    heights: StrPath | Sequence[StrPath | Sequence[StrPath]],
    output: StrPath,
    bbox: Sequence[float],
    *,
    land_cover: StrPath | Sequence[StrPath] = (),
    osm: StrPath | None = None,
    spacing: int = 120,
    threads: int | None = None,
    cache_mib: int = 64,
    scratch_dir: StrPath | None = None,
    attribution: str | None = None,
    progress: Callable[[dict[str, Any]], object] | None = None,
    timeout: float | None = None,
    cancel: CancelToken | None = None,
) -> dict[str, Any]:
    """Compiles an off-road terrain file from DEM and land-cover tiles and
    an OSM extract, as ``wayfarer terrain compile`` does, in this process.

    ``heights`` are the height sources: one tier (a path, or a list of
    ``.tif`` files and directories of them), or a list of tiers, best first
    (GEM-15, then Copernicus GLO-30 for its gaps). ``land_cover`` are ESA
    WorldCover tiles; ``osm`` an ``.osm.pbf`` for the land-cover override
    and the linear features (roads, rivers, fences, cliffs). ``bbox`` is
    ``(min_lng, min_lat, max_lng, max_lat)``. ``spacing`` is the post
    spacing in ticks of 1/120 arc-second (120 is 1″, the default). Use the
    file for travel-time rasters over the ground
    (:meth:`Engine.raster_points` ``terrain=``) and for elevation at
    compile time (:func:`compile` ``terrain=``).

    ``progress`` is called on this thread with ``{"stage", "blocksDone",
    "blocksTotal", "fraction"}``; an exception it raises cancels the
    compile. ``timeout``, ``cancel`` and Ctrl-C stop it; a stopped or
    failed compile leaves no file.
    """
    if isinstance(heights, (str, os.PathLike)):
        tiers = [[os.fspath(heights)]]
    else:
        items = list(heights)
        if items and all(isinstance(item, (str, os.PathLike)) for item in items):
            tiers = [[os.fspath(item) for item in items]]  # type: ignore[arg-type]
        else:
            tiers = [
                [os.fspath(item)]
                if isinstance(item, (str, os.PathLike))
                else [os.fspath(path) for path in item]
                for item in items
            ]
    covers = (
        [os.fspath(land_cover)]
        if isinstance(land_cover, (str, os.PathLike))
        else [os.fspath(path) for path in land_cover]
    )
    return _compile_terrain(
        tiers,
        os.fspath(output),
        _box(bbox),
        land_cover=covers,
        osm=os.fspath(osm) if osm is not None else None,
        spacing=spacing,
        threads=threads,
        cache_mib=cache_mib,
        scratch_dir=os.fspath(scratch_dir) if scratch_dir is not None else None,
        attribution=attribution,
        progress=progress,
        timeout=timeout,
        cancel=cancel,
    )


# ---------------------------------------------------------------------------
# Shared helpers of the keyword forms


def _box(bbox: Sequence[float]) -> tuple[float, float, float, float]:
    min_lng, min_lat, max_lng, max_lat = (float(v) for v in bbox)
    return (min_lng, min_lat, max_lng, max_lat)


def _contours(
    minutes: Iterable[float] | None, distances_m: Iterable[float] | None
) -> list[dict[str, Any]]:
    contours = [{"contour": float(m) * 60.0, "metric": "time_seconds"} for m in (minutes or [])] + [
        {"contour": float(d), "metric": "distance_m"} for d in (distances_m or [])
    ]
    if not contours:
        raise InvalidRequestError("give minutes or distances_m", "invalid_argument")
    return contours


def _ring(area: Any) -> list[dict[str, float]]:
    """A polygon (``__geo_interface__``, GeoJSON) or a ring of points as the
    engine's ring of ``{"lat", "lng"}``, unclosed."""
    geo = getattr(area, "__geo_interface__", None)
    if geo is None and isinstance(area, Mapping) and "type" in area:
        geo = area
    if geo is not None:
        if geo.get("type") != "Polygon":
            raise InvalidRequestError(
                f"expected a Polygon, not a {geo.get('type')}", "invalid_argument"
            )
        ring = [{"lat": float(c[1]), "lng": float(c[0])} for c in geo["coordinates"][0]]
    else:
        ring = [point(p) for p in area]
    if len(ring) > 1 and ring[0] == ring[-1]:
        ring = ring[:-1]
    return ring
