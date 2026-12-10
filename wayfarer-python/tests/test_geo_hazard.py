"""wayfarer.geo's hazard scenarios and critical roads, skipped without the
`geo` extra."""

from __future__ import annotations

import pytest

gpd = pytest.importorskip("geopandas")
shapely = pytest.importorskip("shapely")
pd = pytest.importorskip("pandas")

import wayfarer  # noqa: E402
import wayfarer.geo as wg  # noqa: E402

from .conftest import CASINO, FONTVIEILLE, OFFSHORE, PORT  # noqa: E402

STATUSES = {"unchanged", "slower", "faster", "cut_off", "reconnected", "unreachable"}


def frame(points, **columns):
    return gpd.GeoDataFrame(
        columns,
        geometry=[shapely.Point(lng, lat) for lat, lng in points],
        crs="EPSG:4326",
    )


@pytest.fixture(scope="module")
def flood(engine):
    """A small closed square on the middle of the route from the casino to
    Fontvieille, as a polygon layer."""
    route = engine.route_points([CASINO, FONTVIEILLE], geometry_format="geojson")
    coordinates = route["geojson"]["coordinates"]
    lng, lat = coordinates[len(coordinates) // 2]
    d = 0.0003
    return gpd.GeoDataFrame(
        {"label": ["flood"]},
        geometry=[shapely.box(lng - d, lat - d, lng + d, lat + d)],
        crs="EPSG:4326",
    )


@pytest.fixture
def places():
    return frame([CASINO, PORT, FONTVIEILLE], name=["casino", "port", "fontvieille"])


def test_to_overlays_reads_layers_as_the_cli_does(flood) -> None:
    (overlay,) = wg.to_overlays(flood)
    assert overlay["geometryKind"] == "polygon"
    assert overlay["policy"] == "no_go"
    assert overlay["projectionDistanceM"] == 20
    assert len(overlay["points"]) == 4  # the ring, unclosed
    assert set(overlay["points"][0]) == {"lat", "lng"}

    layer = gpd.GeoDataFrame(
        {
            "policy": ["slow_go", None, None],
            "costMultiplier": [3.0, None, None],
            "projection_distance_m": [None, 50, None],
            "profiles": [None, "wheeled, on_foot", None],
        },
        geometry=[
            shapely.MultiPolygon([shapely.box(7.42, 43.73, 7.421, 43.731)] * 2),
            shapely.LineString([(7.42, 43.73), (7.421, 43.731)]),
            shapely.MultiPoint([(7.42, 43.73), (7.421, 43.731)]),
        ],
        crs="EPSG:4326",
    )
    overlays = wg.to_overlays(layer, "warning", projection_m=5)
    assert [o["geometryKind"] for o in overlays] == ["polygon", "polygon", "line", "point", "point"]
    assert [o["policy"] for o in overlays] == [
        "slow_go",
        "slow_go",
        "warning",
        "warning",
        "warning",
    ]
    assert overlays[0]["costMultiplier"] == 3.0
    assert "costMultiplier" not in overlays[2]
    assert [o["projectionDistanceM"] for o in overlays] == [5, 5, 50, 5, 5]
    assert overlays[2]["profiles"] == ["wheeled", "on_foot"]

    # Reprojected from another CRS.
    (projected,) = wg.to_overlays(flood.to_crs("EPSG:3857"))
    assert projected["points"][0]["lat"] == pytest.approx(overlay["points"][0]["lat"])


def test_to_overlays_checks_its_input() -> None:
    holed = gpd.GeoDataFrame(
        geometry=[
            shapely.Polygon(
                [(7.42, 43.73), (7.43, 43.73), (7.43, 43.74), (7.42, 43.74)],
                [[(7.424, 43.734), (7.426, 43.734), (7.426, 43.736)]],
            )
        ],
        crs="EPSG:4326",
    )
    with pytest.warns(UserWarning, match="hole"):
        wg.to_overlays(holed)
    bad = gpd.GeoDataFrame({"policy": ["flooded"]}, geometry=[shapely.Point(7.42, 43.73)])
    with pytest.raises(wayfarer.InvalidRequestError, match="policy"):
        wg.to_overlays(bad)
    many = gpd.GeoDataFrame(
        geometry=[shapely.Point(7.42, 43.73)] * (wayfarer.MAX_OVERLAYS + 1), crs="EPSG:4326"
    )
    with pytest.raises(wayfarer.InvalidRequestError) as raised:
        wg.to_overlays(many)
    assert raised.value.code == "request_too_large"


def test_scenario_nearest(engine, places, flood) -> None:
    hospitals = frame([FONTVIEILLE], hospital=["H1"])
    result = wg.scenario_nearest(engine, places, hospitals, flood, facility_id="hospital")
    assert isinstance(result, gpd.GeoDataFrame)
    assert result.crs.to_epsg() == 4326
    assert list(result.columns) == ["name", *wg.SCENARIO_PLACE_COLUMNS, "geometry"]
    assert list(result["name"]) == ["casino", "port", "fontvieille"]
    assert set(result["status"]) <= STATUSES
    casino = result.iloc[0]
    assert casino["status"] in {"slower", "cut_off"}
    assert casino["beforeFacilityId"] == "H1"
    assert casino["beforeDurationS"] == pytest.approx(
        engine.nearest_points(CASINO, [FONTVIEILLE])["hits"][0]["durationS"]
    )
    if casino["status"] == "slower":
        assert casino["afterDurationS"] > casino["beforeDurationS"]
        assert casino["extraS"] == pytest.approx(
            casino["afterDurationS"] - casino["beforeDurationS"]
        )
    assert result.iloc[2]["status"] == "unchanged"
    summary = result.attrs["summary"]
    assert summary["placeCount"] == 3
    assert result.attrs["overlayEdgeCount"] > 0
    assert result.attrs["overlayCount"] == 1

    # Overlay dicts work as a hazard too, and so does a layer in another CRS.
    as_dicts = wg.scenario_nearest(engine, places, hospitals, wg.to_overlays(flood))
    projected = wg.scenario_nearest(engine, places.to_crs("EPSG:3857"), hospitals, flood)
    assert list(as_dicts["status"]) == list(result["status"])
    assert list(projected["status"]) == list(result["status"])


def test_scenario_nearest_chunks_and_merges_summaries(engine, places, flood, monkeypatch) -> None:
    hospitals = frame([FONTVIEILLE, CASINO])
    whole = wg.scenario_nearest(engine, places, hospitals, flood)
    monkeypatch.setattr(wg, "MAX_MATRIX_CELLS", 2)  # one place per scenario
    chunked = wg.scenario_nearest(engine, places, hospitals, flood)
    assert list(chunked["status"]) == list(whole["status"])
    for key, value in whole.attrs["summary"].items():
        if value is None:
            assert chunked.attrs["summary"][key] is None
        else:
            assert chunked.attrs["summary"][key] == pytest.approx(value), key


def test_a_hazard_off_the_network_warns(engine, places) -> None:
    far = gpd.GeoDataFrame(geometry=[shapely.box(7.0, 43.0, 7.01, 43.01)], crs="EPSG:4326")
    with pytest.warns(UserWarning, match="reaches no road"):
        result = wg.scenario_nearest(engine, places, frame([FONTVIEILLE]), far)
    assert set(result["status"]) == {"unchanged"}


def test_scenario_matrix(engine, places, flood) -> None:
    result = wg.scenario_matrix(
        engine, places, None, flood, origin_id="name", destination_id="name"
    )
    assert list(result.columns) == [
        "originId",
        "destinationId",
        "status",
        "beforeDurationS",
        "afterDurationS",
        "deltaS",
        "beforeDistanceM",
        "afterDistanceM",
        "deltaDistanceM",
    ]
    assert len(result) == 9
    assert list(result["originId"][:3]) == ["casino"] * 3
    assert list(result["destinationId"][:3]) == ["casino", "port", "fontvieille"]
    cut = result[(result["originId"] == "casino") & (result["destinationId"] == "fontvieille")]
    assert cut["status"].iloc[0] in {"slower", "cut_off"}
    assert result.attrs["summary"]["cellCount"] == 9
    plain = wg.matrix(engine, places)
    assert list(result["beforeDurationS"]) == pytest.approx(list(plain["durationS"]))


def test_scenario_isochrones(engine, places, flood) -> None:
    result = wg.scenario_isochrones(engine, places.iloc[:1], flood, minutes=[10, 5])
    assert list(result.columns) == [
        "name",
        "minutes",
        "part",
        "areaM2",
        "lostEdgeCount",
        "gainedEdgeCount",
        "geometry",
    ]
    assert list(result["minutes"]) == [5.0] * 4 + [10.0] * 4
    assert list(result["part"]) == list(wg.SCENARIO_PARTS) * 2
    ten = result[result["minutes"] == 10].set_index("part")
    assert ten.loc["lost", "lostEdgeCount"] > 0
    assert ten.loc["lost", "areaM2"] > 0
    assert ten.loc["before", "areaM2"] - ten.loc["lost", "areaM2"] + ten.loc[
        "gained", "areaM2"
    ] == pytest.approx(ten.loc["after", "areaM2"], rel=0.05)
    before, after, lost = (ten.loc[p, "geometry"] for p in ("before", "after", "lost"))
    assert before.geom_type == "MultiPolygon"
    assert after.area < before.area
    assert lost.area > 0


def test_scenario_isochrones_errors(engine, flood) -> None:
    points = frame([CASINO, OFFSHORE], name=["casino", "offshore"])
    with pytest.raises(wayfarer.RouteError):
        wg.scenario_isochrones(engine, points, flood, minutes=[5])
    kept = wg.scenario_isochrones(engine, points, flood, minutes=[5], errors="ignore")
    assert list(kept["error"].isna()) == [True] * 4 + [False] * 4
    assert kept.geometry.iloc[4:].isna().all()
    with pytest.raises(wayfarer.InvalidRequestError):
        wg.scenario_isochrones(engine, points, flood, minutes=None)


def test_critical_roads(engine, flood) -> None:
    cell = engine.matrix_points([CASINO], [FONTVIEILLE])["cells"][0]
    used_edge = cell["edgeIds"][len(cell["edgeIds"]) // 2]
    origins = frame([CASINO])
    destinations = frame([FONTVIEILLE])
    result = wg.critical_roads(
        engine,
        origins,
        destinations,
        trips="matrix",
        edges=[used_edge],
        kinds=["bridge", "tunnel"],
        limit=5,
    )
    assert isinstance(result, gpd.GeoDataFrame)
    assert result.crs.to_epsg() == 4326
    assert list(result.columns) == [*wg.CRITICAL_ROAD_COLUMNS, "geometry"]
    assert list(result["rank"]) == [1, 2, 3, 4, 5]
    assert set(result.geom_type) <= {"LineString", "MultiLineString"}
    assert result["osmWayId"].dtype == "Int64"
    assert result.attrs["complete"] is True
    assert result.attrs["mode"] == "matrix"
    assert result.attrs["candidateCount"] > 5
    edge = result[result["source"] == "edge"]
    assert not edge.empty
    assert edge["changedPairCount"].iloc[0] >= 1
    assert (result["affectedPairCount"] == 1).all()


def test_critical_roads_from_a_candidate_layer(engine, flood) -> None:
    candidates = flood.assign(name=["flooded square"])
    result = wg.critical_roads(
        engine,
        frame([CASINO, PORT]),
        frame([FONTVIEILLE]),
        candidates=candidates,
        candidate_id="name",
    )
    # A layer and no kinds: only the layer.
    assert result.attrs["candidateCount"] == 1
    (row,) = result.itertuples()
    assert row.candidateId == "flooded square"
    assert row.source == "geometry"
    assert row.changedPairCount + row.cutOffPairCount >= 1

    # The same square as a standing condition: the scan runs with it closed.
    standing = wg.critical_roads(
        engine,
        frame([CASINO, PORT]),
        frame([FONTVIEILLE]),
        candidates=candidates,
        candidate_id="name",
        standing=flood,
    )
    assert standing.iloc[0]["changedPairCount"] == 0


def test_critical_roads_default_to_bridges_and_take_a_box(engine) -> None:
    places = frame([CASINO, PORT])
    hospitals = frame([FONTVIEILLE])
    bridges = wg.critical_roads(engine, places, hospitals, limit=3)
    assert bridges.attrs["candidateCount"] > 0
    assert set(bridges["source"]) == {"bridge"}
    far = shapely.box(7.0, 43.0, 7.01, 43.01)
    assert wg.critical_roads(engine, places, hospitals, bbox=far).attrs["candidateCount"] == 0
    box = gpd.GeoSeries([far], crs="EPSG:4326")
    assert wg.critical_roads(engine, places, hospitals, bbox=box).attrs["candidateCount"] == 0
    with pytest.raises(ValueError):
        wg.critical_roads(engine, places, hospitals, trips="every")


def test_hazard_batches_stop_on_cancel(engine, places, flood) -> None:
    token = wayfarer.CancelToken()
    token.cancel()
    with pytest.raises(wayfarer.CancelledError):
        wg.scenario_nearest(engine, places, frame([FONTVIEILLE]), flood, cancel=token)
    with pytest.raises(wayfarer.CancelledError):
        wg.scenario_matrix(engine, places, None, flood, cancel=token)
    with pytest.raises(wayfarer.CancelledError):
        wg.scenario_isochrones(engine, places, flood, cancel=token)
    with pytest.raises(wayfarer.CancelledError):
        wg.critical_roads(engine, places, frame([FONTVIEILLE]), cancel=token)
