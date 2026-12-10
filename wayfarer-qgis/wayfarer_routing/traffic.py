"""Traffic speeds documents: the rules that change road speeds per request,
optionally only in weekly time bands (``docs/time-of-day.md``).

The engine takes the JSON form inline in a request (``trafficSpeeds``); the
CSV form is read here, column for column as the CLI's ``--speeds`` reads it,
so the same file means the same thing in both. A rule can also come from a
QGIS feature (see ``geo.traffic_rules_from_source``): its fields are the CSV
columns, its geometry the area or line the rule covers.

Imports nothing from QGIS. The engine validates every rule; this module only
turns rows into rules.
"""

import csv
import io
import json

FORMAT = "wayfarer-traffic-speeds"
FORMAT_VERSION = 1

# CSV column (and layer field) names, with the camelCase spellings a layer
# might use, to the rule key they set.
COLUMNS = {
    "id": "id",
    "road_class": "roadClasses",
    "road_classes": "roadClasses",
    "roadclass": "roadClasses",
    "roadclasses": "roadClasses",
    "highway": "highways",
    "highways": "highways",
    "edge_id": "edgeIds",
    "edge_ids": "edgeIds",
    "edgeid": "edgeIds",
    "edgeids": "edgeIds",
    "osm_way_id": "osmWayIds",
    "osm_way_ids": "osmWayIds",
    "osmwayid": "osmWayIds",
    "osmwayids": "osmWayIds",
    "direction": "direction",
    "speed_kph": "speedKph",
    "speedkph": "speedKph",
    "factor": "factor",
    "profile": "profiles",
    "profiles": "profiles",
    "days": "days",
    "start": "start",
    "end": "end",
}
LIST_KEYS = {"roadClasses", "highways", "edgeIds", "osmWayIds", "profiles"}
INTEGER_KEYS = {"edgeIds", "osmWayIds"}
LOWER_KEYS = {"roadClasses", "profiles", "direction"}


class TrafficSpeedsError(ValueError):
    pass


def column_key(name):
    """The rule key a column or field name sets, or None."""
    return COLUMNS.get(str(name).strip().lower())


def _split(text):
    return [part.strip() for part in text.replace("|", ";").split(";") if part.strip()]


def rule_from_values(values, where="row"):
    """A rule from ``{column name: text}``; names that are not columns are
    ignored, empty cells skipped."""
    rule = {}
    band = {}
    for name, raw in values.items():
        key = column_key(name)
        if key is None or raw is None:
            continue
        if isinstance(raw, float) and raw.is_integer() and key in INTEGER_KEYS | {"id"}:
            raw = int(raw)
        text = str(raw).strip()
        if not text or text == "NULL":
            continue
        if key in ("days", "start", "end"):
            band[key] = text
        elif key in ("speedKph", "factor"):
            try:
                rule[key] = float(text)
            except ValueError:
                raise TrafficSpeedsError("{}: {} {!r} is not a number".format(where, name, text))
        elif key in LIST_KEYS:
            items = _split(text)
            if key in INTEGER_KEYS:
                try:
                    items = [int(item) for item in items]
                except ValueError:
                    raise TrafficSpeedsError("{}: {} {!r} is not a list of ids".format(where, name, text))
            elif key in LOWER_KEYS:
                items = [item.lower() for item in items]
            rule.setdefault(key, []).extend(items)
        elif key in LOWER_KEYS:
            rule[key] = text.lower()
        else:
            rule[key] = text
    if "start" in band or "end" in band:
        if "start" not in band or "end" not in band:
            raise TrafficSpeedsError("{}: a time band needs both start and end".format(where))
        rule["times"] = [band]
    elif "days" in band:
        raise TrafficSpeedsError("{}: days need a start and an end".format(where))
    return rule


def from_csv(text, name=None):
    """The CSV form as a JSON document."""
    lines = [
        line
        for line in text.lstrip("﻿").splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    if not lines:
        raise TrafficSpeedsError("the traffic speeds file has no header row")
    reader = csv.reader(io.StringIO("\n".join(lines)))
    header = next(reader)
    for column in header:
        if column_key(column) is None:
            raise TrafficSpeedsError(
                "unknown column {!r} (id, road_class, highway, edge_id, osm_way_id, direction, "
                "speed_kph, factor, profiles, days, start, end)".format(column)
            )
    rules = []
    for number, row in enumerate(reader, start=2):
        if len(row) > len(header):
            raise TrafficSpeedsError("row {}: {} cells for {} columns".format(number, len(row), len(header)))
        rules.append(rule_from_values(dict(zip(header, row)), "row {}".format(number)))
    return document(rules, name)


def document(rules, name=None):
    speeds = {"format": FORMAT, "formatVersion": FORMAT_VERSION, "rules": list(rules)}
    if name:
        speeds["name"] = name
    return speeds


def load_file(path):
    """A ``.json`` or ``.csv`` traffic speeds file as a JSON document."""
    with open(path, encoding="utf-8-sig") as handle:
        text = handle.read()
    if path.lower().endswith(".json") or text.lstrip().startswith("{"):
        try:
            speeds = json.loads(text)
        except ValueError as error:
            raise TrafficSpeedsError("{}: {}".format(path, error))
        if not isinstance(speeds, dict) or not isinstance(speeds.get("rules"), list):
            raise TrafficSpeedsError("{}: a traffic speeds document needs a 'rules' list".format(path))
        return speeds
    return from_csv(text)


def merge(documents):
    """One document from several (a file and a layer): their rules in order."""
    documents = [d for d in documents if d]
    if not documents:
        return None
    if len(documents) == 1:
        return documents[0]
    merged = document([])
    names = []
    for speeds in documents:
        merged["rules"].extend(speeds.get("rules") or [])
        if speeds.get("name"):
            names.append(speeds["name"])
        if speeds.get("datasetHash"):
            merged["datasetHash"] = speeds["datasetHash"]
    if names:
        merged["name"] = " + ".join(names)
    return merged
