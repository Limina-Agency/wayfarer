"""Traffic speeds files and rules, without QGIS."""

import json

import pytest

from wayfarer_routing import traffic


def test_csv_reads_like_the_cli():
    text = (
        "﻿# weekday peaks\n"
        "id,road_class,factor,speed_kph,days,start,end\n"
        "am,primary;secondary,0.45,,Mo-Fr,07:00,09:30\n"
        "\n"
        'ring,"Residential|track",,20,,,\n'
    )
    speeds = traffic.from_csv(text)
    assert speeds["format"] == "wayfarer-traffic-speeds"
    assert speeds["rules"] == [
        {
            "id": "am",
            "roadClasses": ["primary", "secondary"],
            "factor": 0.45,
            "times": [{"days": "Mo-Fr", "start": "07:00", "end": "09:30"}],
        },
        {"id": "ring", "roadClasses": ["residential", "track"], "speedKph": 20.0},
    ]


def test_csv_errors():
    with pytest.raises(traffic.TrafficSpeedsError, match="unknown column"):
        traffic.from_csv("id,colour\na,red\n")
    with pytest.raises(traffic.TrafficSpeedsError, match="both start and end"):
        traffic.from_csv("factor,start\n0.5,07:00\n")
    with pytest.raises(traffic.TrafficSpeedsError, match="not a number"):
        traffic.from_csv("factor\nslow\n")
    with pytest.raises(traffic.TrafficSpeedsError, match="no header"):
        traffic.from_csv("# nothing\n")


def test_rule_from_layer_values():
    rule = traffic.rule_from_values(
        {"speedKph": 30.0, "osm_way_id": "12;13", "Profiles": "Truck", "name": "ignored", "end": None}
    )
    assert rule == {"speedKph": 30.0, "osmWayIds": [12, 13], "profiles": ["truck"]}


def test_load_and_merge(tmp_path):
    path = tmp_path / "speeds.json"
    path.write_text(json.dumps({"name": "a", "rules": [{"factor": 0.5, "highways": ["primary"]}]}))
    csv_path = tmp_path / "speeds.csv"
    csv_path.write_text("highway,speed_kph\nresidential,20\n")
    merged = traffic.merge([traffic.load_file(str(path)), traffic.load_file(str(csv_path)), None])
    assert [r.get("factor") or r.get("speedKph") for r in merged["rules"]] == [0.5, 20.0]
    assert merged["name"] == "a"
    assert traffic.merge([None]) is None
