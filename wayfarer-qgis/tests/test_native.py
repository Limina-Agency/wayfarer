"""The ctypes binding against the real library, without QGIS."""

import threading

import pytest

from wayfarer_routing import native


def geo(point):
    return {"lat": point[0], "lng": point[1]}


def test_versions(library):
    assert library.versions["abi"] == native.ABI_VERSION
    assert library.versions["library"]


def test_open_info_and_route(library, package_path, points):
    with library.open(package_path) as package:
        assert package.info["edgeCount"] > 0
        assert len(package.info["datasetHash"]) == 64
        result = package.route(
            {"locations": [{"point": geo(points[0])}, {"point": geo(points[2])}], "profile": "wheeled", "include": []}
        )
        assert result["distanceM"] > 0
        assert len(result["geometry"]) >= 2
        assert result["maneuvers"][0]["instruction"]


def test_errors_carry_codes(library, package_path):
    with library.open(package_path) as package:
        with pytest.raises(native.WayfarerError) as raised:
            package.route({"locations": [], "profile": "wheeled"})
        assert raised.value.status in (native.INVALID_ARGUMENT, native.ROUTE_ERROR)
        far = {"lat": 0.0, "lng": 0.0}
        with pytest.raises(native.WayfarerError) as raised:
            package.route({"locations": [{"point": far}, {"point": far}], "profile": "wheeled"})
        assert raised.value.status == native.ROUTE_ERROR
        assert raised.value.code


def test_open_missing_package(library, tmp_path):
    with pytest.raises(native.WayfarerError) as raised:
        library.open(str(tmp_path / "missing.mrt"))
    assert raised.value.status == native.PACKAGE_ERROR


def test_cancelled_token_stops_request(library, package_path, points):
    with library.open(package_path) as package:
        token = library.cancel_token()
        token.cancel()
        with pytest.raises(native.WayfarerError) as raised:
            package.isochrone(
                {"origin": geo(points[0]), "profile": "wheeled", "contours": [{"contour": 600, "metric": "time_seconds"}]},
                token,
            )
        assert raised.value.cancelled
        token.free()
        token.free()  # freeing twice is harmless


def test_requests_in_parallel(library, package_path, points):
    package = library.open(package_path)
    errors = []

    def work(i):
        try:
            a, b = points[i % len(points)], points[(i + 2) % len(points)]
            package.matrix({"sources": [geo(a)], "targets": [geo(b)], "profile": "on_foot"})
        except Exception as error:  # pragma: no cover - reported below
            errors.append(error)

    threads = [threading.Thread(target=work, args=(i,)) for i in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    package.close()
    assert not errors


def test_verify(library, package_path):
    result = library.verify(package_path)
    assert result["datasetHash"]
    assert "trustToken" in result


def test_unicode_path(library, package_path, tmp_path):
    import shutil

    target = tmp_path / "zakopane-łódź.mrt"
    shutil.copy(package_path, target)
    with library.open(str(target)) as package:
        assert package.info["edgeCount"] > 0
