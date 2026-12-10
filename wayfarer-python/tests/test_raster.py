"""Travel-time rasters, in memory and as GeoTIFFs, on the roads alone and over
a terrain file compiled by `wayfarer.compile_terrain`."""

from __future__ import annotations

import math
import typing
from pathlib import Path

import pytest
import wayfarer
from wayfarer import errors, types

from .conftest import CASINO, FONTVIEILLE, MONACO_PBF, TERRAIN_BBOX

np = pytest.importorskip("numpy")

#: The raster's area (min_lng, min_lat, max_lng, max_lat).
AREA = (7.41, 43.725, 7.435, 43.745)


def test_in_memory_raster(engine: wayfarer.Engine) -> None:
    result = engine.raster_points([CASINO], 10, AREA, bands=["time", "road_distance"])
    assert set(result) - {"samples"} <= set(typing.get_type_hints(types.TravelTimeRasterSummary))
    assert result["cells"] == result["width"] * result["height"]
    assert 0 < result["reachedCells"] < result["cells"]
    values = wayfarer.raster_array(result)
    assert values.shape == (2, result["height"], result["width"])
    time = values[0]
    reached = time[~np.isnan(time)]
    assert reached.size == result["reachedCells"]
    assert 0 <= reached.min() and reached.max() <= 10
    # The raw form keeps the nodata value and float32.
    raw = wayfarer.raster_array(result, nodata=None)
    assert raw.dtype == np.float32
    assert (raw[0] == result["nodata"]).sum() == result["cells"] - result["reachedCells"]


def test_transform_places_the_cells(engine: wayfarer.Engine) -> None:
    result = engine.raster_points([CASINO], 5, AREA, cell_arcsec=1)
    a, b, c, d, e, f = wayfarer.raster_transform(result)
    assert a == pytest.approx(1 / 3600) and e == pytest.approx(-1 / 3600)
    assert b == d == 0
    assert (c, f) == (result["bbox"][0], result["bbox"][3])
    # The cell holding the facility is reached within a minute or so.
    values = wayfarer.raster_array(result)[0]
    col = int((CASINO[1] - c) / a)
    row = int((CASINO[0] - f) / e)
    assert values[row, col] < 2


def test_facility_band_allocates(engine: wayfarer.Engine) -> None:
    result = engine.raster_points(
        [CASINO, FONTVIEILLE], 15, AREA, bands=["facility"], facility_ids=[11, 22]
    )
    assert result["sampleFormat"] == "uint32"
    ids = wayfarer.raster_array(result)[0]
    assert set(np.unique(ids[~np.isnan(ids)])) == {11.0, 22.0}


def test_reverse_and_seconds(engine: wayfarer.Engine) -> None:
    forward = engine.raster_points([CASINO], 5, AREA)
    reverse = engine.raster_points([CASINO], 5, AREA, direction="reverse", time_unit="seconds")
    assert reverse["timeUnit"] == "seconds"
    assert np.nanmax(wayfarer.raster_array(reverse)) > 60
    assert forward["reachedCells"] > 0 and reverse["reachedCells"] > 0


def test_geotiff(engine: wayfarer.Engine, tmp_path: Path) -> None:
    out = tmp_path / "access.tif"
    result = engine.raster_points([CASINO], 10, AREA, path=out)
    assert "samples" not in result
    assert result["output"] == str(out)
    assert result["bytes"] == out.stat().st_size > 0
    assert out.read_bytes()[:4] in (b"II*\x00", b"MM\x00*")
    plain = engine.raster_points([CASINO], 10, AREA, path=tmp_path / "plain.tif", compress=False)
    assert plain["bytes"] > result["bytes"]
    assert not list(tmp_path.glob("*partial*"))


def test_failed_raster_leaves_no_file(engine: wayfarer.Engine, tmp_path: Path) -> None:
    out = tmp_path / "never.tif"
    with pytest.raises(errors.InvalidRequestError):
        engine.raster_points([CASINO], 10, (7.5, 43.7, 7.4, 43.8), path=out)
    assert list(tmp_path.iterdir()) == []
    with pytest.raises(errors.InvalidRequestError, match="facility_ids"):
        engine.raster_points([CASINO], 10, AREA, facility_ids=[1, 2])
    with pytest.raises(errors.InvalidRequestError, match="samples"):
        wayfarer.raster_array({"bands": ["time"]})


def test_raster_cancels(engine: wayfarer.Engine) -> None:
    token = wayfarer.CancelToken()
    token.cancel()
    with pytest.raises(errors.CancelledError):
        engine.raster_points([CASINO], 10, AREA, cancel=token)


# ---------------------------------------------------------------------------
# Terrain


def test_terrain_compile_report(terrain: Path) -> None:
    assert terrain.stat().st_size > 0


def test_terrain_compile_progress_and_errors(tmp_path: Path, terrain: Path) -> None:
    from .dem import write_dem

    dem = tmp_path / "flat.tif"
    write_dem(dem, 7.39, 43.76, 216, 180, 1 / 3600, lambda r, c: 10.0)
    reports: list[dict] = []
    result = wayfarer.compile_terrain(
        [[dem]], tmp_path / "flat.wtr", TERRAIN_BBOX, progress=reports.append
    )
    assert result["posts"] > 0 and result["postsWithoutHeight"] == 0
    assert result["heightsByTier"] == [result["posts"]]
    assert result["osm"] is None
    assert reports and reports[-1]["fraction"] == 1.0
    assert len(result["terrainHash"]) == 64

    with pytest.raises(errors.InvalidRequestError):
        wayfarer.compile_terrain([], tmp_path / "none.wtr", TERRAIN_BBOX)
    with pytest.raises(errors.CompileError):
        wayfarer.compile_terrain(tmp_path / "missing.tif", tmp_path / "none.wtr", TERRAIN_BBOX)
    assert not (tmp_path / "none.wtr").exists()

    def stop(_: dict) -> None:
        raise KeyboardInterrupt

    with pytest.raises(KeyboardInterrupt):
        wayfarer.compile_terrain(
            dem, tmp_path / "stopped.wtr", TERRAIN_BBOX, osm=MONACO_PBF, progress=stop
        )
    assert not (tmp_path / "stopped.wtr").exists()


def test_raster_over_terrain(engine: wayfarer.Engine, terrain: Path) -> None:
    straight = engine.raster_points([CASINO], 10, AREA)
    ground = engine.raster_points([CASINO], 10, AREA, terrain=terrain)
    assert straight["offRoad"]["model"] == "straight_line"
    assert ground["offRoad"]["model"] == "terrain"
    assert ground["timings"]["terrainMs"] >= 0
    assert ground["reachedCells"] > 0
    with pytest.raises(errors.InvalidRequestError):
        engine.raster_points([CASINO], 10, AREA, terrain=Path(MONACO_PBF))


def test_compile_with_terrain_elevation(terrain: Path, tmp_path: Path) -> None:
    result = wayfarer.compile(
        MONACO_PBF,
        tmp_path / "elevation.mrt",
        country="MC",
        attribute_groups=["elevation"],
        terrain=terrain,
    )
    assert Path(result["package"]).exists()


# ---------------------------------------------------------------------------
# GeoDataFrames


def test_geo_raster_from_facilities(engine: wayfarer.Engine) -> None:
    geo = pytest.importorskip("wayfarer.geo")
    import geopandas as gpd
    from shapely.geometry import Point

    facilities = gpd.GeoDataFrame(
        {"station": [5, 8]},
        geometry=[Point(CASINO[1], CASINO[0]), Point(FONTVIEILLE[1], FONTVIEILLE[0])],
        crs=4326,
    ).to_crs(3857)
    result = geo.travel_time_raster(
        engine, facilities, 10, facility_id="station", bands=["time", "facility"], margin_m=1000
    )
    assert "samples" not in result
    values = result["values"]
    assert values.shape == (2, result["height"], result["width"])
    assert set(np.unique(values[1][~np.isnan(values[1])])) <= {5.0, 8.0}
    west, _, _, north = result["bbox"]
    assert result["transform"][2] == west and result["transform"][5] == north
    # The default box holds both facilities with the margin around them.
    assert west < min(CASINO[1], FONTVIEILLE[1]) - 0.01
    assert not math.isnan(float(np.nanmax(values[0])))
