"""The walking pace model and its calibration from GPS tracks, and the SAR
reach keyword form that takes it."""

from __future__ import annotations

from pathlib import Path

import pytest
import wayfarer
from wayfarer import errors

from .conftest import CASINO

#: 2026-06-01T08:00Z, Unix ms.
START_MS = 1780300800000


def walk(minutes: float, speed_mps: float, climb: float = 0.0) -> list[tuple]:
    """A walk north from Monaco, a fix every 10 s, rising `climb` m per km."""
    points = []
    for i in range(int(minutes * 6) + 1):
        metres = i * 10 * speed_mps
        points.append(
            (
                43.70 + metres / 111_195.0,
                7.42,
                50.0 + climb * metres / 1000.0,
                START_MS + i * 10_000,
            )
        )
    return points


def gpx(points: list[tuple]) -> str:
    import datetime as dt

    def stamp(ms: int) -> str:
        return dt.datetime.fromtimestamp(ms / 1000, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")

    body = "".join(
        f'<trkpt lat="{lat:.7f}" lon="{lng:.7f}">'
        f"<ele>{ele:.1f}</ele><time>{stamp(t)}</time></trkpt>"
        for lat, lng, ele, t in points
    )
    return (
        '<?xml version="1.0"?><gpx version="1.1" creator="test" '
        'xmlns="http://www.topografix.com/GPX/1/1"><trk><trkseg>'
        f"{body}</trkseg></trk></gpx>"
    )


def test_default_model() -> None:
    model = wayfarer.default_pace_model()
    assert {"flatSpeedMmS", "slopePermille", "timePercentilesPermille"} <= set(model)


def test_calibrate_from_gpx_files(tmp_path: Path) -> None:
    files = []
    for index, speed in enumerate((0.9, 0.95, 1.0)):
        path = tmp_path / f"team-{index}.gpx"
        path.write_text(gpx(walk(30, speed)), encoding="utf-8")
        files.append(path)
    fitted = wayfarer.calibrate_pace(files, label="team A", trail="path")
    model, report = fitted["model"], fitted["report"]
    default = wayfarer.default_pace_model()
    # A team slower than the default's flat speed comes out slower.
    assert model["flatSpeedMmS"] < default["flatSpeedMmS"]
    assert report["tracksIn"] == 3
    assert "team A" in str(model["source"])


def test_calibrate_from_point_lists_and_a_base() -> None:
    base = wayfarer.default_pace_model()
    fitted = wayfarer.calibrate_pace(tracks=[walk(40, 1.4, climb=50)], base=base, refit_curve=False)
    assert fitted["model"]["slopePermille"] == base["slopePermille"]
    assert fitted["model"]["flatSpeedMmS"] != base["flatSpeedMmS"]


def test_too_little_walking(tmp_path: Path) -> None:
    with pytest.raises(errors.InvalidRequestError) as raised:
        wayfarer.calibrate_pace(tracks=[walk(1, 1.0)])
    assert raised.value.code == "not_enough_data"
    assert "report" in raised.value.details
    with pytest.raises(errors.InvalidRequestError, match="trail"):
        wayfarer.calibrate_pace(tracks=[walk(30, 1.0)], trail="ice")
    junk = tmp_path / "junk.gpx"
    junk.write_text("<kml/>", encoding="utf-8")
    with pytest.raises(errors.InvalidRequestError, match="gpx"):
        wayfarer.calibrate_pace(junk)


def test_sar_reach_point_takes_a_pace(engine: wayfarer.Engine) -> None:
    if not wayfarer.versions()["sar"]:
        pytest.skip("built without the sar feature")
    model = wayfarer.calibrate_pace(tracks=[walk(30, 0.8), walk(30, 0.85)])["model"]
    slow = engine.sar_reach_point(CASINO, 0.5, pace=model, max_edges=10)
    usual = engine.sar_reach_point(CASINO, 0.5, max_edges=10)
    assert slow["areas"] and usual["areas"]
    with pytest.raises(errors.InvalidRequestError, match="hours"):
        engine.sar_reach_point(CASINO)
