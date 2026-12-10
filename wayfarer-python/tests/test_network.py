"""Network export: the package's road network as GIS layers, in memory, to
files, and as GeoDataFrames."""

from __future__ import annotations

import json
import typing
from pathlib import Path

import pytest
import wayfarer
from wayfarer import errors, types

#: A box over the harbour and Monaco-Ville (min_lng, min_lat, max_lng, max_lat).
HARBOUR = (7.415, 43.728, 7.430, 43.740)


def test_edges_in_memory(engine: wayfarer.Engine) -> None:
    result = engine.network_layers("edges", profiles=["wheeled"])
    assert result["format"] == "geojson"
    assert result["profiles"] == ["wheeled"]
    assert result["layers"] == [
        {"layer": "edges", "featureCount": len(result["collection"]["features"])}
    ]
    feature = result["collection"]["features"][0]
    assert feature["geometry"]["type"] == "LineString"
    properties = feature["properties"]
    for key in ("edgeId", "osmWayId", "roadClass", "lengthM", "wheeledAccess", "wheeledSpeedKph"):
        assert key in properties
    # One profile asked for: no other profile's columns.
    assert "onFootAccess" not in properties
    assert "networkLayer" not in properties


def test_bbox_keeps_fewer_edges(engine: wayfarer.Engine) -> None:
    everything = engine.network_layers()["layers"][0]["featureCount"]
    harbour = engine.network_layers(bbox=HARBOUR)["layers"][0]["featureCount"]
    assert 0 < harbour < everything


def test_all_layers_are_tagged(engine: wayfarer.Engine) -> None:
    result = engine.network_layers("all")
    layers = [layer["layer"] for layer in result["layers"]]
    assert layers == list(wayfarer.NETWORK_LAYERS)
    tagged = {f["properties"]["networkLayer"] for f in result["collection"]["features"]}
    assert tagged <= set(layers)
    assert "edges" in tagged
    assert result["connectivity"], "components need the connectivity summary"


def test_layers_to_files(engine: wayfarer.Engine, tmp_path: Path) -> None:
    out = tmp_path / "network.geojson"
    result = engine.network_layers(["edges", "restrictions"], path=out)
    assert "collection" not in result
    paths = {layer["layer"]: Path(layer["path"]) for layer in result["layers"]}
    assert paths == {
        "edges": tmp_path / "network-edges.geojson",
        "restrictions": tmp_path / "network-restrictions.geojson",
    }
    collection = json.loads(paths["edges"].read_text(encoding="utf-8"))
    assert len(collection["features"]) == result["layers"][0]["featureCount"]
    assert set(result) <= set(typing.get_type_hints(types.NetworkExportResult))


def test_csv_to_a_file(engine: wayfarer.Engine, tmp_path: Path) -> None:
    out = tmp_path / "edges.csv"
    result = engine.network_layers(path=out, bbox=HARBOUR)
    assert result["format"] == "csv"
    lines = out.read_text(encoding="utf-8").splitlines()
    assert len(lines) == result["layers"][0]["featureCount"] + 1
    assert "WKT" in lines[0] or "wkt" in lines[0]


def test_memory_takes_geojson_only(engine: wayfarer.Engine) -> None:
    with pytest.raises(errors.InvalidRequestError, match="give a path"):
        engine.network_layers(format="csv")
    with pytest.raises(errors.InvalidRequestError):
        engine.network_layers("everything")


def test_request_dict(engine: wayfarer.Engine) -> None:
    result = engine.export_network({"layers": ["components"], "profiles": ["wheeled"]})
    assert result["layers"][0]["layer"] == "components"
    assert all(f["properties"]["profile"] == "wheeled" for f in result["collection"]["features"])
    assert wayfarer.REQUEST_SCHEMAS["export_network"] == "network-export-request"


# ---------------------------------------------------------------------------
# GeoDataFrames

geo = pytest.importorskip("wayfarer.geo")


def test_geo_network_edges(engine: wayfarer.Engine) -> None:
    from shapely.geometry import box

    edges = geo.network(engine, profiles=["on_foot"], bbox=box(*HARBOUR))
    assert edges.crs.to_epsg() == 4326
    assert (
        len(edges)
        == engine.network_layers(profiles=["on_foot"], bbox=HARBOUR)["layers"][0]["featureCount"]
    )
    assert {"edgeId", "onFootDurationS", "roadClass"} <= set(edges.columns)
    assert (edges.geom_type == "LineString").all()


def test_geo_network_several_layers(engine: wayfarer.Engine) -> None:
    frames = geo.network(engine, "all", profiles=["wheeled"])
    assert list(frames) == list(wayfarer.NETWORK_LAYERS)
    assert len(frames["components"]) > 0
    assert "networkLayer" not in frames["edges"].columns
    assert set(frames["components"]["profile"]) == {"wheeled"}


def test_geo_network_bbox_from_a_frame(engine: wayfarer.Engine) -> None:
    import geopandas as gpd
    from shapely.geometry import box

    # In Web Mercator: reprojected to EPSG:4326 for its bounds.
    area = gpd.GeoDataFrame(geometry=[box(*HARBOUR)], crs=4326).to_crs(3857)
    edges = geo.network(engine, bbox=area)
    assert 0 < len(edges) < engine.network_layers()["layers"][0]["featureCount"]
