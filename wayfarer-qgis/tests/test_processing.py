"""Every Processing algorithm, run headless in QGIS on a real package."""

import json
import os

import pytest

from conftest import point_layer, polygon_layer


@pytest.fixture(scope="module")
def run(qgis_app, package_path):
    import processing
    from qgis.core import QgsProcessingContext, QgsProcessingFeedback

    class Feedback(QgsProcessingFeedback):
        def __init__(self):
            super().__init__()
            self.warnings = []

        def pushWarning(self, text):  # noqa: N802
            self.warnings.append(text)
            super().pushWarning(text)

    def _run(name, params):
        params = dict(params)
        params.setdefault("PACKAGE", package_path)
        feedback = Feedback()
        context = QgsProcessingContext()
        result = processing.run("wayfarer:" + name, params, feedback=feedback, context=context)
        result["_warnings"] = feedback.warnings
        result["_context"] = context
        return result

    return _run


def layer_of(result, key):
    value = result[key]
    if isinstance(value, str):
        return result["_context"].getMapLayer(value)
    return value


def features(layer):
    return list(layer.getFeatures())


def test_provider_lists_every_algorithm(qgis_app):
    from qgis.core import QgsApplication

    names = {a.name() for a in QgsApplication.processingRegistry().providerById("wayfarer").algorithms()}
    assert {
        "compile_package",
        "compile_from_layers",
        "package_info",
        "route_through_points",
        "routes_between_layers",
        "optimize_trip",
        "od_matrix",
        "nearest_facilities",
        "service_areas",
        "area_reach",
        "travel_time_raster",
        "hazard_impact",
        "critical_roads",
        "map_match",
        "snap_points",
        "sar_reach",
        "export_network",
    } <= names


def test_compile_package(run, tmp_path, library):
    if not library.has_compiler:
        pytest.skip("library without compiler")
    from conftest import MONACO_PBF

    out = str(tmp_path / "compiled.mrt")
    result = run(
        "compile_package",
        {"INPUT": MONACO_PBF, "OUTPUT": out, "PROFILES": [0, 1, 2], "MAKE_DEFAULT": False, "PACKAGE": None},
    )
    report = json.loads(result["REPORT"])
    assert report["edgeCount"] > 1000
    assert result["OUTPUT"] == out


def test_compile_package_clipped_and_joined(run, tmp_path, library, package_path):
    if not library.has_compiler:
        pytest.skip("library without compiler")
    import shutil

    from conftest import MONACO_PBF

    params = {"INPUT": MONACO_PBF, "MAKE_DEFAULT": False, "PACKAGE": None}
    whole = run("compile_package", {**params, "OUTPUT": str(tmp_path / "whole.mrt")})
    copy = str(tmp_path / "copy.osm.pbf")
    shutil.copyfile(MONACO_PBF, copy)
    joined = run("compile_package", {**params, "MORE_INPUTS": [copy], "OUTPUT": str(tmp_path / "joined.mrt")})
    nodes = lambda result: json.loads(result["REPORT"])["nodeCount"]  # noqa: E731
    assert nodes(joined) == nodes(whole)

    area = polygon_layer([[(43.73, 7.42), (43.73, 7.43), (43.74, 7.43), (43.74, 7.42)]])
    clipped = run("compile_package", {**params, "CLIP": area, "OUTPUT": str(tmp_path / "clipped.mrt")})
    assert 0 < nodes(clipped) < nodes(whole)


def monaco_layer(name):
    from qgis.core import QgsVectorLayer

    from conftest import MONACO_PBF

    layer = QgsVectorLayer("{}|layername={}".format(MONACO_PBF, name), name, "ogr")
    assert layer.isValid()
    return layer


def editable_copy(layer, path):
    """The layer saved to a GeoPackage, as someone would before editing it."""
    from qgis.core import QgsCoordinateTransformContext, QgsVectorFileWriter, QgsVectorLayer

    options = QgsVectorFileWriter.SaveVectorOptions()
    options.driverName = "GPKG"
    error = QgsVectorFileWriter.writeAsVectorFormatV3(layer, path, QgsCoordinateTransformContext(), options)
    assert error[0] == QgsVectorFileWriter.NoError, error
    copy = QgsVectorLayer(path, "roads", "ogr")
    assert copy.isValid()
    return copy


def durations(library, package, pairs, profile="wheeled"):
    handle = library.open(package)
    out = []
    for a, b in pairs:
        request = {
            "profile": profile,
            "locations": [{"point": {"lat": a[0], "lng": a[1]}}, {"point": {"lat": b[0], "lng": b[1]}}],
        }
        out.append(round(handle.route(request)["durationS"], 1))
    handle.close()
    return out


def test_compile_from_unedited_layers_matches_the_extract(run, tmp_path, library, package_path, points):
    if not library.has_compiler:
        pytest.skip("library without compiler")
    from conftest import MONACO_PBF

    out = str(tmp_path / "layers.mrt")
    kept = str(tmp_path / "kept.osm.pbf")
    result = run(
        "compile_from_layers",
        {
            "ROADS": [monaco_layer("lines"), monaco_layer("multipolygons")],
            "NODES": monaco_layer("points"),
            "ORIGINAL": MONACO_PBF,
            "OUTPUT": out,
            "PROFILES": [0, 1, 2],
            "COUNTRY": "MC",
            "MAKE_DEFAULT": False,
            "PBF_OUT": kept,
            "PACKAGE": None,
        },
    )
    report = json.loads(result["REPORT"])
    layers = report["layers"]
    assert layers["ways"] > 2000 and layers["nodeTagsApplied"] > 100
    assert result["RESTRICTIONS"] >= 40 and layers["relationsKept"] >= 40
    assert os.path.exists(kept)
    pairs = [(a, b) for a in points for b in points if a != b]
    for profile in ("wheeled", "on_foot"):
        assert durations(library, out, pairs, profile) == durations(library, package_path, pairs, profile)


def test_compile_from_edited_layers(run, tmp_path, library, package_path, points):
    """A deleted road is gone and a road drawn in QGIS is used."""
    if not library.has_compiler:
        pytest.skip("library without compiler")
    from qgis.core import QgsFeature, QgsGeometry, QgsPointXY

    from conftest import MONACO_PBF

    roads = editable_copy(monaco_layer("lines"), str(tmp_path / "roads.gpkg"))
    a, b = points[0], points[2]
    # The road drawn between two points 1.4 km apart, its ends 1 m from
    # where the points snap: the loose ends are joined to those roads.
    handle = library.open(package_path)
    snapped = []
    for lat, lng in (a, b):
        hit = handle.snap({"point": {"lat": lat, "lng": lng}, "profile": "wheeled", "candidateLimit": 1})
        snapped.append(hit["candidates"][0]["snappedPoint"])
    handle.close()
    before = durations(library, package_path, [(a, b)])[0]
    roads.startEditing()
    feature = QgsFeature(roads.fields())
    feature["highway"] = "primary"
    feature["other_tags"] = '"maxspeed"=>"90"'
    line = [QgsPointXY(p["lng"], p["lat"] + 0.000009) for p in snapped]
    feature.setGeometry(QgsGeometry.fromPolylineXY(line))
    assert roads.addFeature(feature)
    assert roads.commitChanges()

    out = str(tmp_path / "edited.mrt")
    result = run(
        "compile_from_layers",
        {
            "ROADS": [roads],
            "ORIGINAL": MONACO_PBF,
            "CONNECT_ENDS": 2.0,
            "OUTPUT": out,
            "PROFILES": [0],
            "MAKE_DEFAULT": False,
            "PACKAGE": None,
        },
    )
    assert json.loads(result["REPORT"])["layers"]["endsConnected"] == 2
    after = durations(library, out, [(a, b)])[0]
    assert after < before * 0.7

    # Take the new road away again by clearing its highway: a line without
    # one is not a road.
    roads.startEditing()
    new_id = max(f.id() for f in roads.getFeatures())
    roads.changeAttributeValue(new_id, roads.fields().lookupField("highway"), None)
    assert roads.commitChanges()
    out2 = str(tmp_path / "reverted.mrt")
    run(
        "compile_from_layers",
        {
            "ROADS": [roads],
            "ORIGINAL": MONACO_PBF,
            "OUTPUT": out2,
            "PROFILES": [0],
            "MAKE_DEFAULT": False,
            "PACKAGE": None,
        },
    )
    assert durations(library, out2, [(a, b)])[0] == pytest.approx(before, rel=0.05)


def test_package_info(run):
    result = run("package_info", {"VERIFY": True})
    info = json.loads(result["INFO"])
    assert info["verified"]["datasetHash"] == info["datasetHash"]
    assert len(result["DATASET_HASH"]) == 64


def test_route_through_points_in_order_and_groups(run, points):
    from qgis.PyQt.QtCore import QVariant

    layer = point_layer(
        [(lat, lng, {"seq": 5 - i, "team": "a" if i < 3 else "b"}) for i, (lat, lng) in enumerate(points)],
        fields=[("seq", QVariant.Int), ("team", QVariant.String)],
    )
    result = run(
        "route_through_points",
        {"INPUT": layer, "ORDER_FIELD": "seq", "GROUP_FIELD": "team", "PROFILE": 0, "OUTPUT": "memory:"},
    )
    out = layer_of(result, "OUTPUT")
    rows = {f["group"]: f for f in features(out)}
    assert set(rows) == {"a", "b"}
    assert rows["a"]["status"] == "ok" and rows["a"]["pointCount"] == 3
    assert rows["a"]["distanceM"] > 0 and rows["a"].geometry().length() > 0
    assert rows["b"]["pointCount"] == 2


def test_routes_between_layers_with_alternatives(run, points):
    starts = point_layer(points[:2])
    ends = point_layer(points[2:4])
    result = run(
        "routes_between_layers",
        {"START": starts, "START_ID": "name", "END": ends, "END_ID": "name", "MODE": 1, "ALTERNATIVES": 1, "OUTPUT": "memory:"},
    )
    out = features(layer_of(result, "OUTPUT"))
    pairs = {(f["sourceId"], f["targetId"]) for f in out}
    assert len(pairs) == 4
    assert all(f["status"] == "ok" for f in out)
    assert all(f["minutes"] > 0 for f in out)


def test_unreachable_pair_is_kept_with_status(run, points):
    starts = point_layer(points[:1])
    ends = point_layer([(10.0, 10.0)])
    result = run("routes_between_layers", {"START": starts, "END": ends, "OUTPUT": "memory:"})
    out = features(layer_of(result, "OUTPUT"))
    assert len(out) == 1 and out[0]["status"] != "ok" and not out[0].hasGeometry()


def test_od_matrix_square_and_lines(run, points):
    layer = point_layer(points)
    result = run("od_matrix", {"SOURCES": layer, "SOURCE_ID": "name", "GEOMETRY": 1, "PROFILE": 3, "OUTPUT": "memory:"})
    out = features(layer_of(result, "OUTPUT"))
    assert len(out) == len(points) ** 2
    diagonal = [f for f in out if f["sourceId"] == f["targetId"]]
    assert all(f["distanceM"] < 50 for f in diagonal)
    assert all(f["status"] == "reachable" for f in out)


def test_od_matrix_in_another_crs(run, points):
    """A layer in Web Mercator gives the same answer as in WGS 84."""
    from qgis.core import QgsCoordinateReferenceSystem, QgsCoordinateTransform, QgsProject, QgsPointXY

    transform = QgsCoordinateTransform(
        QgsCoordinateReferenceSystem("EPSG:4326"), QgsCoordinateReferenceSystem("EPSG:3857"), QgsProject.instance()
    )
    projected = []
    for lat, lng in points[:2]:
        p = transform.transform(QgsPointXY(lng, lat))
        projected.append((p.y(), p.x()))
    a = run("od_matrix", {"SOURCES": point_layer(points[:2]), "OUTPUT": "memory:"})
    b = run("od_matrix", {"SOURCES": point_layer(projected, crs="EPSG:3857"), "OUTPUT": "memory:"})
    da = sorted(f["durationS"] for f in features(layer_of(a, "OUTPUT")))
    db = sorted(f["durationS"] for f in features(layer_of(b, "OUTPUT")))
    assert da == pytest.approx(db, abs=1.0)


def test_nearest_facilities(run, points):
    incidents = point_layer(points[:2])
    facilities = point_layer(points[2:])
    result = run(
        "nearest_facilities",
        {"INCIDENTS": incidents, "INCIDENT_ID": "name", "FACILITIES": facilities, "FACILITY_ID": "name", "K": 2, "OUTPUT": "memory:"},
    )
    out = features(layer_of(result, "OUTPUT"))
    assert len(out) == 4
    for incident in ("p0", "p1"):
        hits = sorted((f for f in out if f["sourceId"] == incident), key=lambda f: f["rank"])
        assert [f["rank"] for f in hits] == [1, 2]
        assert hits[0]["cost"] <= hits[1]["cost"]
        assert hits[0].hasGeometry()


def test_nearest_facilities_keeps_no_hit_and_source_error_rows(run, points):
    from qgis.core import NULL

    off_network = (10.0, 10.0)
    result = run(
        "nearest_facilities",
        {
            "INCIDENTS": point_layer([points[0], off_network]),
            "INCIDENT_ID": "name",
            "FACILITIES": point_layer([off_network]),
            "FACILITY_ID": "name",
            "OUTPUT": "memory:",
        },
    )
    out = features(layer_of(result, "OUTPUT"))
    assert len(out) == 2
    rows = {f["sourceId"]: f for f in out}
    assert rows["p0"]["error"] == "unreachable"
    assert rows["p1"]["error"] == "no_candidate"
    for row in rows.values():
        assert not row.hasGeometry()
        assert all(
            row[name] == NULL
            for name in ("targetId", "rank", "cost", "distanceM", "durationS", "minutes")
        )


def test_service_areas_per_point_and_together(run, points):
    layer = point_layer(points[:3])
    result = run(
        "service_areas",
        {"INPUT": layer, "ID_FIELD": "name", "CONTOURS": "2,4", "METRIC": 0, "MODE": 0, "OUTPUT": "memory:"},
    )
    out = features(layer_of(result, "OUTPUT"))
    assert len(out) == 6
    by_origin = {}
    for f in out:
        by_origin.setdefault(f["originId"], {})[f["minutes"]] = f.geometry().area()
    for areas in by_origin.values():
        assert areas[4.0] >= areas[2.0] > 0
    together = run(
        "service_areas",
        {"INPUT": layer, "CONTOURS": "3", "MODE": 1, "DIRECTION": 1, "OUTPUT": "memory:"},
    )
    out = features(layer_of(together, "OUTPUT"))
    assert len(out) == 1 and out[0]["direction"] == "reverse" and out[0].geometry().area() > 0


def test_service_areas_by_distance(run, points):
    result = run(
        "service_areas",
        {"INPUT": point_layer(points[:1]), "CONTOURS": "1", "METRIC": 1, "PROFILE": 3, "OUTPUT": "memory:"},
    )
    out = features(layer_of(result, "OUTPUT"))
    assert out[0]["metric"] == "distance_m" and out[0]["contour"] == 1000.0


def test_area_reach(run, points):
    lat, lng = points[1]
    d = 0.002
    ring = [(lat - d, lng - d), (lat - d, lng + d), (lat + d, lng + d), (lat + d, lng - d), (lat - d, lng - d)]
    result = run("area_reach", {"INPUT": polygon_layer([ring]), "CONTOURS": "2", "OUTPUT": "memory:"})
    out = features(layer_of(result, "OUTPUT"))
    assert len(out) == 1 and out[0].geometry().area() > 0


def test_optimize_trip(run, points):
    layer = point_layer(points)
    result = run("optimize_trip", {"INPUT": layer, "ID_FIELD": "name", "END": 2, "STOPS": "memory:", "LEGS": "memory:"})
    stops = sorted(features(layer_of(result, "STOPS")), key=lambda f: f["sequence"])
    legs = features(layer_of(result, "LEGS"))
    assert stops[0]["stopId"] == "p0"
    assert sorted(f["stopId"] for f in stops) == sorted("p{}".format(i) for i in range(len(points)))
    assert len(legs) == len(points)  # round trip
    assert legs[-1]["toId"] == "p0"
    assert all(f.hasGeometry() for f in legs)


def test_map_match_points_and_lines(run, points, package_path):
    from qgis.core import QgsFeature, QgsGeometry, QgsPointXY, QgsVectorLayer
    from qgis.PyQt.QtCore import QVariant

    # A trace along a real route, with a little noise.
    import wayfarer_routing.engine as engine

    package = engine.open_package(package_path)
    route = package.route(
        {"locations": [{"point": {"lat": points[0][0], "lng": points[0][1]}}, {"point": {"lat": points[2][0], "lng": points[2][1]}}],
         "profile": "wheeled", "include": []}
    )
    geometry = route["geometry"][:: max(1, len(route["geometry"]) // 25)]
    fixes = [
        (p["lat"] + (0.00003 if i % 2 else -0.00003), p["lng"], {"track": "t1", "t": i * 5})
        for i, p in enumerate(geometry)
    ]
    layer = point_layer(fixes, fields=[("track", QVariant.String), ("t", QVariant.Int)])
    result = run(
        "map_match",
        {"INPUT": layer, "TRACK_FIELD": "track", "ORDER_FIELD": "t", "PATHS": "memory:", "SAMPLES": "memory:"},
    )
    paths = features(layer_of(result, "PATHS"))
    samples = features(layer_of(result, "SAMPLES"))
    assert paths and paths[0].geometry().length() > 0
    assert len(samples) == len(fixes)
    assert sum(1 for s in samples if s["status"] == "matched") >= len(fixes) * 0.8

    lines = QgsVectorLayer("LineString?crs=EPSG:4326", "tracks", "memory")
    feature = QgsFeature()
    feature.setGeometry(QgsGeometry.fromPolylineXY([QgsPointXY(lng, lat) for lat, lng, _ in fixes]))
    lines.dataProvider().addFeatures([feature])
    result = run("map_match", {"INPUT": lines, "PATHS": "memory:", "SAMPLES": "memory:"})
    assert features(layer_of(result, "PATHS"))


def test_snap_points(run, points):
    layer = point_layer(points[:2] + [(10.0, 10.0)])
    result = run("snap_points", {"INPUT": layer, "ID_FIELD": "name", "RADIUS": 300, "OUTPUT": "memory:"})
    out = {f["id"]: f for f in features(layer_of(result, "OUTPUT"))}
    assert out["p0"]["snapped"] == 1 and out["p0"]["snapDistanceM"] < 300
    assert out["p2"]["snapped"] == 0


def test_closures_change_the_answer(run, points):
    """A no-go polygon around the destination's roads cuts it off."""
    lat, lng = points[2]
    d = 0.0015
    ring = [(lat - d, lng - d), (lat - d, lng + d), (lat + d, lng + d), (lat + d, lng - d), (lat - d, lng - d)]
    starts = point_layer(points[:1])
    ends = point_layer(points[2:3])
    open_run = run("routes_between_layers", {"START": starts, "END": ends, "OUTPUT": "memory:"})
    closed_run = run(
        "routes_between_layers",
        {"START": starts, "END": ends, "OVERLAYS": polygon_layer([ring]), "OUTPUT": "memory:"},
    )
    before = features(layer_of(open_run, "OUTPUT"))[0]
    after = features(layer_of(closed_run, "OUTPUT"))[0]
    assert before["status"] == "ok"
    assert after["status"] != "ok" or after["durationS"] > before["durationS"]


def test_slow_go_policy_field(run, points):
    from qgis.PyQt.QtCore import QVariant

    lat, lng = points[1]
    d = 0.01
    ring = [(lat - d, lng - d), (lat - d, lng + d), (lat + d, lng + d), (lat + d, lng - d), (lat - d, lng - d)]
    slow = polygon_layer([ring], fields=[("policy", QVariant.String), ("costMultiplier", QVariant.Double)],
                         values=[{"policy": "slow_go", "costMultiplier": 3.0}])
    starts, ends = point_layer(points[:1]), point_layer(points[2:3])
    plain = run("routes_between_layers", {"START": starts, "END": ends, "OUTPUT": "memory:"})
    slowed = run("routes_between_layers", {"START": starts, "END": ends, "OVERLAYS": slow, "OUTPUT": "memory:"})
    a = features(layer_of(plain, "OUTPUT"))[0]
    b = features(layer_of(slowed, "OUTPUT"))[0]
    assert b["cost"] > a["cost"] * 1.5


def test_hazard_impact(run, points):
    lat, lng = points[2]
    d = 0.0015
    ring = [(lat - d, lng - d), (lat - d, lng + d), (lat + d, lng + d), (lat + d, lng - d), (lat - d, lng - d)]
    hazard = polygon_layer([ring])
    facilities = point_layer(points[:1])
    places = point_layer(points[1:])
    result = run(
        "hazard_impact",
        {
            "OVERLAYS": hazard,
            "FACILITIES": facilities,
            "PLACES": places,
            "PLACE_ID": "name",
            "CONTOURS": "3",
            "PLACES_OUT": "memory:",
            "COVERAGE_OUT": "memory:",
        },
    )
    rows = {f["placeId"]: f for f in features(layer_of(result, "PLACES_OUT"))}
    assert set(rows) == {"p0", "p1", "p2", "p3"}
    # The place inside the closed polygon is cut off or slower; the others
    # are known before and after.
    assert rows["p1"]["status"] in ("cut_off", "slower")
    assert all(r["beforeMinutes"] is not None for r in rows.values())
    cover = features(layer_of(result, "COVERAGE_OUT"))
    scenarios = {f["scenario"] for f in cover}
    assert {"before", "after"} <= scenarios


def test_hazard_impact_without_the_scenario_call(run, points, monkeypatch):
    # Libraries before wayfarer_scenario: two runs compared in Python, same
    # outputs and fields.
    from wayfarer_routing import native

    monkeypatch.setattr(native.Package, "can_scenario", property(lambda self: False))
    test_hazard_impact(run, points)


def test_hazard_impact_matches_without_the_scenario_call(run, library, points, monkeypatch):
    if not hasattr(library._lib, "wayfarer_scenario"):
        pytest.skip("library without scenarios")
    from wayfarer_routing import native

    lat, lng = points[2]
    d = 0.0015
    ring = [(lat - d, lng - d), (lat - d, lng + d), (lat + d, lng + d), (lat + d, lng - d), (lat - d, lng - d)]
    params = {
        "OVERLAYS": polygon_layer([ring]),
        "FACILITIES": point_layer(points[:2]),
        "PLACES": point_layer(points[2:]),
        "PLACE_ID": "name",
        "CONTOURS": "",
        "PLACES_OUT": "memory:",
    }

    def rows():
        result = run("hazard_impact", dict(params))
        return {
            f["placeId"]: (f["status"], f["beforeFacilityId"], f["afterFacilityId"], f["facilityChanged"])
            for f in features(layer_of(result, "PLACES_OUT"))
        }

    native_rows = rows()
    monkeypatch.setattr(native.Package, "can_scenario", property(lambda self: False))
    assert rows() == native_rows


def test_critical_roads(run, library, points):
    if not hasattr(library._lib, "wayfarer_criticality"):
        pytest.skip("library without the criticality scan")
    lat, lng = points[2]
    d = 0.0008
    slope = polygon_layer(
        [[(lat - d, lng - d), (lat - d, lng + d), (lat + d, lng + d), (lat + d, lng - d), (lat - d, lng - d)]]
    )
    result = run(
        "critical_roads",
        {
            "FROM": point_layer(points[1:]),
            "TO": point_layer(points[:1]),
            "AUTO": [0, 1],
            "CANDIDATES": slope,
            "LIMIT": 5,
            "OUTPUT": "memory:",
        },
    )
    rows = features(layer_of(result, "OUTPUT"))
    assert 1 <= len(rows) <= 5
    assert [f["rank"] for f in rows] == list(range(1, len(rows) + 1))
    assert all(f["source"] in ("bridge", "tunnel", "geometry") for f in rows)
    top = rows[0]
    assert top["cutOffTrips"] > 0 or top["totalExtraMinutes"] > 0
    assert any(f.hasGeometry() for f in rows)


def test_critical_roads_needs_a_new_library(run, library, points):
    if hasattr(library._lib, "wayfarer_criticality"):
        pytest.skip("library has the criticality scan")
    from qgis.core import QgsProcessingException

    with pytest.raises(QgsProcessingException):
        run("critical_roads", {"FROM": point_layer(points[1:]), "TO": point_layer(points[:1]), "OUTPUT": "memory:"})


def test_sar_reach(run, library, points):
    if not library.has_sar:
        pytest.skip("library without SAR")
    from qgis.PyQt.QtCore import QVariant

    lat, lng = points[4]
    d = 0.001
    zone = polygon_layer(
        [[(lat - d, lng - d), (lat - d, lng + d), (lat + d, lng + d), (lat + d, lng - d), (lat - d, lng - d)]],
        fields=[("kind", QVariant.String), ("id", QVariant.String)],
        values=[{"kind": "avoid", "id": "quarry"}],
    )
    destinations = point_layer(points[:1])
    result = run(
        "sar_reach",
        {
            "LKP": "{},{} [EPSG:4326]".format(lng, lat),
            "ELAPSED_H": 0.25,
            "ZONES": zone,
            "DESTINATIONS": destinations,
            "DESTINATION_ID": "name",
            "SECTORS": 8,
            "AREAS": "memory:",
            "ROUTES": "memory:",
        },
    )
    areas = features(layer_of(result, "AREAS"))
    assert {f["person"] for f in areas} == {"fast", "typical", "slow"}
    assert all(f.geometry().area() > 0 for f in areas)
    routes = features(layer_of(result, "ROUTES"))
    assert any(f["kind"] == "destination" and f["target"] == "p0" for f in routes)
    assert all(f.hasGeometry() for f in routes)


def test_extra_options_json_and_bad_json(run, points):
    from qgis.core import QgsProcessingException

    starts, ends = point_layer(points[:1]), point_layer(points[2:3])
    ok = run(
        "routes_between_layers",
        {"START": starts, "END": ends, "OPTIONS_JSON": '{"costing": {"avoidMotorways": 1.0}}', "OUTPUT": "memory:"},
    )
    assert features(layer_of(ok, "OUTPUT"))[0]["status"] == "ok"
    with pytest.raises(QgsProcessingException):
        run("routes_between_layers", {"START": starts, "END": ends, "OPTIONS_JSON": "{not json", "OUTPUT": "memory:"})


def test_failed_origin_is_an_error_feature(run, points):
    layer = point_layer([points[0], (10.0, 10.0)])
    result = run("service_areas", {"INPUT": layer, "ID_FIELD": "name", "CONTOURS": "2", "OUTPUT": "memory:"})
    out = features(layer_of(result, "OUTPUT"))
    failed = [f for f in out if f["error"]]
    assert len(failed) == 1 and failed[0]["originId"] == "p1" and not failed[0].hasGeometry()
    assert any(f.hasGeometry() for f in out)
    assert result["_warnings"]


def test_export_network(run, library, tmp_path, points):
    if not hasattr(library._lib, "wayfarer_export_network"):
        pytest.skip("library without network export")
    lat, lng = points[1]
    out = str(tmp_path / "net.geojson")
    result = run(
        "export_network",
        {
            "LAYERS": [0, 1, 2],
            "PROFILES": [0, 3],
            "EXTENT": "{},{},{},{} [EPSG:4326]".format(lng - 0.005, lng + 0.005, lat - 0.005, lat + 0.005),
            "OUTPUT": out,
            "LOAD": True,
        },
    )
    summary = json.loads(result["SUMMARY"])
    assert summary["profiles"] == ["wheeled", "on_foot"]
    edges = next(l for l in summary["layers"] if l["layer"] == "edges")
    assert edges["featureCount"] > 0
    from qgis.core import QgsVectorLayer

    layer = QgsVectorLayer(edges["path"], "edges", "ogr")
    assert layer.isValid() and layer.featureCount() == edges["featureCount"]
    assert layer.fields().lookupField("wheeledAccess") >= 0
    assert len(result["_context"].layersToLoadOnCompletion()) == 3


def test_export_network_needs_a_new_library(run, library, tmp_path):
    if hasattr(library._lib, "wayfarer_export_network"):
        pytest.skip("library has network export")
    from qgis.core import QgsProcessingException

    with pytest.raises(QgsProcessingException):
        run("export_network", {"OUTPUT": str(tmp_path / "net.geojson")})


def route_minutes(run, points, extra):
    layer = point_layer([points[0], points[2]])
    params = {"INPUT": layer, "PROFILE": 0, "OUTPUT": "memory:"}
    params.update(extra)
    result = run("route_through_points", params)
    (row,) = features(layer_of(result, "OUTPUT"))
    assert row["status"] == "ok"
    return row["durationS"], result


def test_traffic_speeds_file_applies_in_its_time_band(run, points, tmp_path):
    speeds = tmp_path / "peak.csv"
    speeds.write_text(
        "id,road_class,factor,days,start,end\n"
        "peak,motorway;primary;secondary;tertiary;residential;other,0.5,Mo-Fr,07:00,09:30\n"
    )
    free, _ = route_minutes(run, points, {})
    # Monday 2026-12-07 08:00 in Monaco (UTC+1), then Sunday noon.
    peak, result = route_minutes(
        run, points, {"TRAFFIC_FILE": str(speeds), "DEPARTURE": "2026-12-07T08:00:00+01:00"}
    )
    sunday, _ = route_minutes(run, points, {"TRAFFIC_FILE": str(speeds), "DEPARTURE": "2026-12-06T12:00:00+01:00"})
    assert peak > free * 1.5
    assert sunday == pytest.approx(free, rel=0.01)
    from qgis.core import QgsProcessingException

    with pytest.raises(QgsProcessingException, match="departure time"):
        route_minutes(run, points, {"TRAFFIC_FILE": str(speeds)})


def test_traffic_speeds_layer_covers_an_area(run, points):
    from qgis.PyQt.QtCore import QVariant

    lats = [p[0] for p in points]
    lngs = [p[1] for p in points]
    ring = [
        (min(lats) - 0.01, min(lngs) - 0.01),
        (min(lats) - 0.01, max(lngs) + 0.01),
        (max(lats) + 0.01, max(lngs) + 0.01),
        (max(lats) + 0.01, min(lngs) - 0.01),
    ]
    area = polygon_layer([ring], fields=[("speed_kph", QVariant.Double)], values=[{"speed_kph": 10.0}])
    free, _ = route_minutes(run, points, {})
    slow, _ = route_minutes(run, points, {"TRAFFIC_LAYER": area})
    assert slow > free * 1.5


def test_vehicle_options_reach_the_request(run, points):
    free, _ = route_minutes(run, points, {})
    capped, _ = route_minutes(run, points, {"TOP_SPEED": 15})
    assert capped > free * 1.2
    # Truck dimensions and loads are accepted (Monaco has no limits to hit).
    route_minutes(
        run,
        points,
        {"TRUCK_HEIGHT": 3.2, "TRUCK_WEIGHT": 12, "TRUCK_HAZMAT": [0, 2], "TRUCK_TUNNEL": 2, "BICYCLE_TYPE": 0},
    )


def test_travel_time_raster(run, points, tmp_path, library):
    from qgis.core import QgsPointXY, QgsRasterLayer
    from qgis.PyQt.QtCore import QVariant

    if not hasattr(library._lib, "wayfarer_travel_time_raster"):
        pytest.skip("library without wayfarer_travel_time_raster")
    facilities = point_layer(
        [(lat, lng, {"code": 10 + i}) for i, (lat, lng) in enumerate(points[:2])],
        fields=[("code", QVariant.Int)],
    )
    out = str(tmp_path / "minutes.tif")
    result = run(
        "travel_time_raster",
        {"INPUT": facilities, "ID_FIELD": "code", "MAX_MINUTES": 5, "CELL": 2, "FACILITY_BAND": True, "OUTPUT": out},
    )
    summary = json.loads(result["SUMMARY"])
    assert summary["bands"] == ["time", "facility"] and summary["reachedCells"] > 0
    raster = QgsRasterLayer(result["OUTPUT"], "minutes")
    assert raster.isValid() and raster.bandCount() == 2
    assert raster.crs().authid() == "EPSG:4326"
    provider = raster.dataProvider()
    lat, lng = points[0]
    value, ok = provider.sample(QgsPointXY(lng, lat), 1)
    assert ok and 0 <= value < 2
    facility, ok = provider.sample(QgsPointXY(lng, lat), 2)
    assert ok and facility == 10
