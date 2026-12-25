"""The engine, the compiler and the error mapping, on a Monaco package compiled
by `wayfarer.compile`."""

from __future__ import annotations

import _thread
import json
import math
import pickle
import random
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest
import wayfarer
from wayfarer import errors

from .conftest import CASINO, FONTVIEILLE, MONACO_PBF, OFFSHORE, PORT


def big_matrix_request(n: int = 500, profile: str = "on_foot") -> dict:
    """A matrix long enough to cancel while it runs (about a second in a
    release build)."""
    rng = random.Random(7)
    points = [
        {"lat": 43.726 + rng.random() * 0.018, "lng": 7.411 + rng.random() * 0.03} for _ in range(n)
    ]
    return {"sources": points, "targets": points, "profile": profile, "includeEdgeIds": False}


# ---------------------------------------------------------------------------
# Compile, open, verify


def test_compile_writes_the_same_package_as_the_cli(compiled: dict, monaco_info: dict) -> None:
    # scripts/check.sh compiles the same input with `wayfarer compile
    # --country MC --graph-id monaco`; packages are the same bytes.
    assert compiled["datasetHash"] == monaco_info["datasetHash"]
    assert compiled["contentHash"] == monaco_info["contentHash"]
    assert compiled["byteLen"] == monaco_info["byteLen"]
    assert compiled["graphId"] == "monaco"


def test_compile_reports_progress(compiled: dict) -> None:
    reports = compiled["progress"]
    assert reports, "the progress callback was never called"
    assert {"stage", "stageFraction", "overall", "message"} <= reports[0].keys()
    overall = [report["overall"] for report in reports]
    assert overall == sorted(overall)
    assert overall[-1] == pytest.approx(1.0)


def test_compile_request_takes_the_cli_json(tmp_path: Path) -> None:
    out = tmp_path / "monaco.mrt"
    request = json.dumps({"input": str(MONACO_PBF), "output": str(out), "country": "MC"})
    result = wayfarer.compile_request(request)
    assert Path(result["package"]) == out
    assert out.exists()


def test_compile_clips_and_joins_extracts(tmp_path: Path, compiled: dict) -> None:
    def clip(name: str, west: float, east: float) -> Path:
        path = tmp_path / name
        ring = [[west, 43.7], [east, 43.7], [east, 43.8], [west, 43.8], [west, 43.7]]
        path.write_text(json.dumps({"type": "Polygon", "coordinates": [ring]}))
        return path

    part = wayfarer.compile(
        MONACO_PBF, tmp_path / "part.mrt", clip=clip("part.geojson", 7.42, 7.43)
    )
    assert 0 < part["nodeCount"] < compiled["nodeCount"]
    # The fixture and a copy of it join to the fixture.
    copy = tmp_path / "copy.osm.pbf"
    copy.write_bytes(MONACO_PBF.read_bytes())
    both = wayfarer.compile(
        [MONACO_PBF, copy], tmp_path / "both.mrt", country="MC", graph_id="monaco"
    )
    assert both["contentHash"] == compiled["contentHash"]
    assert any("MC" in warning for warning in both["inputWarnings"])
    with pytest.raises(ValueError, match="at least one"):
        wayfarer.compile([], tmp_path / "none.mrt")
    with pytest.raises(errors.InvalidRequestError, match="clip polygon"):
        wayfarer.compile(MONACO_PBF, tmp_path / "bad.mrt", clip=tmp_path / "missing.geojson")


def test_compile_errors(tmp_path: Path) -> None:
    with pytest.raises(errors.CompileError) as raised:
        wayfarer.compile(tmp_path / "missing.osm.pbf", tmp_path / "out.mrt")
    assert raised.value.code == "failed"
    with pytest.raises(errors.InvalidRequestError) as raised:
        wayfarer.compile_request({"input": "a.osm.pbf"})
    assert raised.value.code == "invalid_argument"
    assert "output" in raised.value.message


def test_compile_cancel_and_timeout(tmp_path: Path) -> None:
    token = wayfarer.CancelToken()
    token.cancel()
    with pytest.raises(errors.CancelledError) as raised:
        wayfarer.compile(MONACO_PBF, tmp_path / "a.mrt", cancel=token)
    assert raised.value.code == "cancelled"
    with pytest.raises(errors.DeadlineExceededError) as raised:
        wayfarer.compile(MONACO_PBF, tmp_path / "b.mrt", timeout=0)
    assert isinstance(raised.value, TimeoutError)
    assert not (tmp_path / "a.mrt").exists()
    assert not (tmp_path / "b.mrt").exists()


def test_compile_stops_when_progress_raises(tmp_path: Path) -> None:
    def progress(report: dict) -> None:
        raise RuntimeError("stop")

    with pytest.raises(RuntimeError, match="stop"):
        wayfarer.compile(MONACO_PBF, tmp_path / "c.mrt", progress=progress)
    assert not (tmp_path / "c.mrt").exists()


def test_verify_and_trusted_open(package: Path, monaco_info: dict) -> None:
    verification = wayfarer.verify(package)
    assert verification["datasetHash"] == monaco_info["datasetHash"]
    assert verification["trustToken"]
    with wayfarer.Engine(package, trust_token=verification["trustToken"]) as trusted:
        assert trusted.info()["validation"] == "trusted"


def test_open_options_and_info(package: Path, monaco_info: dict) -> None:
    engine = wayfarer.Engine.open(
        package,
        memory_profile="mobile",
        memory_budget_bytes=32 << 20,
        matrix_preparation_bytes=0,
        warm_up=True,
    )
    info = engine.info()
    assert info["memoryProfile"] == "mobile"
    assert info["graphId"] == "monaco"
    assert info["datasetHash"] == monaco_info["datasetHash"]
    assert engine.path == package
    assert "monaco.mrt" in repr(engine)
    engine.close()
    assert engine.closed
    engine.close()
    with pytest.raises(errors.InvalidRequestError, match="closed"):
        engine.info()
    with pytest.raises(errors.InvalidRequestError):
        wayfarer.Engine(package, memory_profile="phone")


def test_versions() -> None:
    versions = wayfarer.versions()
    assert versions["library"] == wayfarer.__version__
    assert versions["compiler"] is True
    assert len(versions["readableFormats"]) == 2


# ---------------------------------------------------------------------------
# Requests


def test_route_as_dict_and_as_json(engine: wayfarer.Engine) -> None:
    request = {
        "locations": [
            {"point": {"lat": CASINO[0], "lng": CASINO[1]}},
            {"point": {"lat": PORT[0], "lng": PORT[1]}},
            {"point": {"lat": FONTVIEILLE[0], "lng": FONTVIEILLE[1]}},
        ],
        "profile": "wheeled",
    }
    route = engine.route(request)
    assert route["distanceM"] > 1000
    assert route["durationS"] > 60
    assert len(route["geometry"]) > 10
    assert route["sourceId"] == "monaco"
    assert engine.route(json.dumps(request))["distanceM"] == route["distanceM"]


def test_route_points(engine: wayfarer.Engine) -> None:
    route = engine.route_points([CASINO, FONTVIEILLE], geometry_format="geojson")
    assert route["geojson"]["type"] == "LineString"
    assert route["geometry"] == []
    walk = engine.route_points(
        [{"lat": CASINO[0], "lng": CASINO[1]}, {"type": "Point", "coordinates": FONTVIEILLE[::-1]}],
        "on_foot",
    )
    assert walk["durationS"] > route["durationS"]
    with_alternatives = engine.route_points([CASINO, FONTVIEILLE], alternatives=2)
    assert "alternatives" in with_alternatives


def test_point_forms() -> None:
    assert wayfarer.point((1.5, 2.5)) == {"lat": 1.5, "lng": 2.5}
    assert wayfarer.point({"lat": 1, "lng": 2}) == {"lat": 1.0, "lng": 2.0}
    assert wayfarer.point({"type": "Point", "coordinates": [2, 1]}) == {"lat": 1.0, "lng": 2.0}

    class Geo:
        __geo_interface__ = {"type": "Point", "coordinates": (2.0, 1.0)}

    assert wayfarer.point(Geo()) == {"lat": 1.0, "lng": 2.0}
    with pytest.raises(errors.InvalidRequestError):
        wayfarer.point({"type": "LineString", "coordinates": [[0, 0], [1, 1]]})


def test_matrix(engine: wayfarer.Engine) -> None:
    result = engine.matrix_points([CASINO, FONTVIEILLE], [PORT, FONTVIEILLE, OFFSHORE])
    assert result["sourceCount"] == 2 and result["targetCount"] == 3
    cells = {(c["sourceIndex"], c["targetIndex"]): c for c in result["cells"]}
    assert cells[(1, 1)]["durationS"] == 0
    assert cells[(0, 0)]["durationS"] > 0
    assert cells[(0, 2)]["durationS"] is None
    assert cells[(0, 2)]["failureReason"]
    square = engine.matrix_points([CASINO, PORT])
    assert square["targetCount"] == 2


def test_pairwise(engine: wayfarer.Engine) -> None:
    result = engine.pairwise([CASINO, CASINO, PORT, OFFSHORE], [FONTVIEILLE, PORT, CASINO, PORT])
    matrix = engine.matrix_points([CASINO], [FONTVIEILLE])["cells"][0]
    assert result["durationS"][0] == matrix["durationS"]
    assert result["distanceM"][0] == matrix["distanceM"]
    assert all(value > 0 for value in result["durationS"][:3])
    assert result["durationS"][3] is None
    assert result["failureReason"][3]
    with pytest.raises(errors.InvalidRequestError):
        engine.pairwise([CASINO], [])
    with pytest.raises(errors.InvalidRequestError, match="profile"):
        engine.pairwise([CASINO], [PORT], "hovercraft")


def test_nearest(engine: wayfarer.Engine) -> None:
    result = engine.nearest_points(CASINO, [FONTVIEILLE, PORT, OFFSHORE], k=2)
    assert [hit["targetIndex"] for hit in result["hits"]] == [1, 0]
    reverse = engine.nearest_points(CASINO, [FONTVIEILLE, PORT], k=1, direction="to_source")
    assert reverse["hits"][0]["targetIndex"] == 1


def test_trip(engine: wayfarer.Engine) -> None:
    result = engine.trip_points([CASINO, FONTVIEILLE, PORT], end="return_to_start")
    assert sorted(result["order"]) == [0, 1, 2]
    assert len(result["legs"]) == 3


def test_isochrone(engine: wayfarer.Engine) -> None:
    result = engine.isochrone_point(CASINO, [5, 10])
    assert [b["contour"] for b in result["buckets"]] == [300.0, 600.0]
    assert all(b["polygon"]["type"] == "MultiPolygon" for b in result["buckets"])
    small, large = (len(b["edgeIds"]) for b in result["buckets"])
    assert large > small
    by_distance = engine.isochrone_point(CASINO, distances_m=[500], polygons=False)
    assert by_distance["buckets"][0]["metric"] == "distance_m"
    assert by_distance["buckets"][0].get("polygon") is None
    with pytest.raises(errors.InvalidRequestError):
        engine.isochrone_point(CASINO)


def test_area_isochrone(engine: wayfarer.Engine) -> None:
    lat, lng = CASINO
    area = [
        {"lat": lat - 0.001, "lng": lng - 0.001},
        {"lat": lat - 0.001, "lng": lng + 0.001},
        {"lat": lat + 0.001, "lng": lng + 0.001},
        {"lat": lat + 0.001, "lng": lng - 0.001},
    ]
    result = engine.area_isochrone(
        {
            "area": area,
            "profile": "on_foot",
            "contours": [{"contour": 300, "metric": "time_seconds"}],
            "polygons": {},
        }
    )
    assert result["buckets"][0]["polygon"]["type"] == "MultiPolygon"


def test_match(engine: wayfarer.Engine) -> None:
    route = engine.route_points([CASINO, PORT])
    trace = route["geometry"][:: max(1, len(route["geometry"]) // 10)]
    result = engine.match_points(
        [(p["lat"], p["lng"]) for p in trace],
        times_ms=[1_700_000_000_000 + 5_000 * i for i in range(len(trace))],
    )
    assert result["matchedSampleCount"] >= len(trace) - 2
    assert result["subPaths"]
    with pytest.raises(errors.RouteError) as raised:
        engine.match_points([OFFSHORE, OFFSHORE])
    assert raised.value.code == "no_match"
    with pytest.raises(errors.InvalidRequestError):
        engine.match({"samples": [], "profile": "wheeled"})
    with pytest.raises(errors.InvalidRequestError):
        engine.match_points([CASINO, PORT], times_ms=[1])


def test_snap_and_project(engine: wayfarer.Engine) -> None:
    snapped = engine.snap_point(CASINO, candidate_limit=3)
    assert 1 <= len(snapped["candidates"]) <= 3
    assert engine.snap_point(OFFSHORE)["candidates"] == []
    projection = engine.project(
        {
            "geometryKind": "line",
            "points": [{"lat": CASINO[0], "lng": CASINO[1]}, {"lat": PORT[0], "lng": PORT[1]}],
            "projectionDistanceM": 20,
        }
    )
    assert isinstance(projection, dict)
    with pytest.raises(errors.InvalidRequestError):
        engine.project({"geometryKind": "line", "points": [], "projectionDistanceM": 20})


def test_sar_reach(engine: wayfarer.Engine) -> None:
    if not wayfarer.versions()["sar"]:
        pytest.skip("built without the sar feature")
    result = engine.sar_reach({"lastKnown": {"lat": CASINO[0], "lng": CASINO[1]}, "elapsedS": 1800})
    assert result["areas"]
    assert result["elapsedS"] == 1800


def test_request_schemas_name_files() -> None:
    from .conftest import REPO

    for method, schema in wayfarer.REQUEST_SCHEMAS.items():
        assert (REPO / "schema" / f"{schema}.json").exists(), method


# ---------------------------------------------------------------------------
# Errors


def test_package_errors(tmp_path: Path) -> None:
    with pytest.raises(errors.PackageError) as raised:
        wayfarer.Engine(tmp_path / "missing.mrt")
    assert raised.value.code == "not_found"
    junk = tmp_path / "junk.mrt"
    junk.write_bytes(b"not a package")
    with pytest.raises(errors.PackageError) as raised:
        wayfarer.verify(junk)
    assert raised.value.code in {"invalid_package", "io"}


def test_invalid_requests(engine: wayfarer.Engine) -> None:
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.route({"locations": [], "profile": "wheeled"})
    assert isinstance(raised.value, ValueError)
    assert raised.value.code == "invalid_request"
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.snap({"point": {"lat": 1, "lng": 2}})
    assert raised.value.code == "invalid_argument"
    assert "profile" in raised.value.message
    with pytest.raises(errors.InvalidRequestError):
        engine.route("{not json")
    with pytest.raises(errors.InvalidRequestError):
        engine.route_points([CASINO, PORT], "hovercraft")
    too_many = [{"lat": CASINO[0], "lng": CASINO[1]}] * (math.isqrt(wayfarer.MAX_MATRIX_CELLS) + 1)
    with pytest.raises(errors.InvalidRequestError) as raised:
        engine.matrix({"sources": too_many, "targets": too_many, "profile": "wheeled"})
    assert raised.value.code == "request_too_large"
    with pytest.raises(errors.InvalidRequestError, match="timeout"):
        engine.route_points([CASINO, PORT], timeout=-1)


def test_route_errors_carry_the_error_object(engine: wayfarer.Engine) -> None:
    with pytest.raises(errors.RouteError) as raised:
        engine.route_points([CASINO, OFFSHORE])
    error = raised.value
    assert error.code == "no_candidate"
    assert error.details["code"] == "no_candidate"
    assert error.details["segmentIndex"] == 0
    assert "diagnostics" in error.details
    assert isinstance(error, errors.WayfarerError)
    copy = pickle.loads(pickle.dumps(error))
    assert (type(copy), copy.code, copy.details) == (type(error), error.code, error.details)


def test_results_carry_the_api_version_and_the_request_warnings(engine: wayfarer.Engine) -> None:
    casino = {"lat": CASINO[0], "lng": CASINO[1]}
    plain = engine.matrix({"sources": [casino], "targets": [casino], "profile": "wheeled"})
    assert (plain["apiVersion"], plain["warnings"]) == (1, [])
    request = {
        "apiVersion": 1,
        "sources": [casino],
        "targets": [casino],
        "profile": "default",
        "colour": "red",
    }
    with pytest.warns(errors.WayfarerWarning) as caught:
        result = engine.matrix(request)
    codes = sorted((w.message.code, w.message.path) for w in caught)
    assert codes == [("deprecated", "profile"), ("unknown_key", "colour")]
    assert sorted((w["code"], w["path"]) for w in result["warnings"]) == codes
    with pytest.raises(errors.WayfarerError) as raised:
        engine.matrix({**request, "apiVersion": 2})
    assert raised.value.code == "unsupported_api_version"
    assert raised.value.details["apiVersion"] == 1


def test_request_warnings_become_python_warnings() -> None:
    # The native module hands a request's warnings to errors._warn.
    with pytest.warns(errors.WayfarerWarning, match="colour") as caught:
        errors._warn([{"code": "unknown_key", "path": "colour", "message": "unknown key"}])
    warning = caught[0].message
    assert isinstance(warning, errors.WayfarerWarning)
    assert (warning.code, warning.path) == ("unknown_key", "colour")
    assert warning.details["message"] == "unknown key"


def test_timeout_and_cancel(engine: wayfarer.Engine) -> None:
    with pytest.raises(errors.DeadlineExceededError) as raised:
        engine.route_points([CASINO, FONTVIEILLE], timeout=0)
    assert raised.value.code == "deadline_exceeded"
    assert isinstance(raised.value, TimeoutError)
    assert isinstance(raised.value, errors.CancelledError)
    token = wayfarer.CancelToken()
    assert not token.cancelled
    token.cancel()
    assert token.cancelled
    for call in (
        lambda: engine.route_points([CASINO, FONTVIEILLE], cancel=token),
        lambda: engine.matrix_points([CASINO], [FONTVIEILLE], cancel=token),
        lambda: engine.isochrone_point(CASINO, [5], cancel=token),
        lambda: engine.nearest_points(CASINO, [PORT], cancel=token),
        lambda: engine.trip_points([CASINO, PORT], cancel=token),
        lambda: engine.match_points([CASINO, PORT], cancel=token),
        lambda: engine.pairwise([CASINO], [PORT], cancel=token),
    ):
        with pytest.raises(errors.CancelledError) as raised:
            call()
        assert raised.value.code == "cancelled"
        assert not isinstance(raised.value, errors.DeadlineExceededError)


def test_cancel_from_another_thread(engine: wayfarer.Engine) -> None:
    request = big_matrix_request()
    started = time.monotonic()
    engine.matrix(request)
    full = time.monotonic() - started
    token = wayfarer.CancelToken()
    threading.Timer(min(0.05, full / 4), token.cancel).start()
    started = time.monotonic()
    with pytest.raises(errors.CancelledError):
        engine.matrix(request, cancel=token)
    assert time.monotonic() - started < full


def test_ctrl_c_interrupts_a_request(engine: wayfarer.Engine) -> None:
    # On the main thread, a KeyboardInterrupt stops the search and is raised
    # once it has returned.
    if threading.current_thread() is not threading.main_thread():
        pytest.skip("signals reach the main thread only")
    request = big_matrix_request()
    threading.Timer(0.05, _thread.interrupt_main).start()
    with pytest.raises(KeyboardInterrupt):
        engine.matrix(request)
    # The engine is still usable.
    assert engine.route_points([CASINO, PORT])["distanceM"] > 0


# ---------------------------------------------------------------------------
# Threads


def test_one_engine_serves_many_threads(engine: wayfarer.Engine) -> None:
    rng = random.Random(3)
    pairs = [
        (
            (43.727 + rng.random() * 0.015, 7.412 + rng.random() * 0.025),
            (43.727 + rng.random() * 0.015, 7.412 + rng.random() * 0.025),
        )
        for _ in range(64)
    ]

    def distance(pair: tuple) -> float | None:
        try:
            return engine.route_points(list(pair))["distanceM"]
        except errors.RouteError:
            return None

    serial = [distance(pair) for pair in pairs]
    with ThreadPoolExecutor(max_workers=8) as pool:
        threaded = list(pool.map(distance, pairs))
    assert threaded == serial
    assert sum(value is not None for value in serial) > 32


def test_searches_release_the_gil(engine: wayfarer.Engine) -> None:
    # While another thread runs a long matrix, this one keeps running Python.
    request = big_matrix_request()
    done = threading.Event()

    def work() -> None:
        engine.matrix(request)
        done.set()

    worker = threading.Thread(target=work)
    worker.start()
    ticks = 0
    while not done.is_set():
        ticks += 1
        time.sleep(0.001)
    worker.join()
    assert ticks > 5
