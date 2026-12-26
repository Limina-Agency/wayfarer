"""Conversions between QGIS features and Wayfarer's JSON geometry.

Wayfarer speaks WGS 84 longitude and latitude ({"lat", "lng"}); layers in
other coordinate systems are transformed on the way in, and every output is
written in EPSG:4326 (Processing reprojects it where the user asks).

The conventions match the CLI's GIS file input and output, so a layer means
the same thing to both:

* A point's id is the chosen id field, else the feature id.
* A closures layer gives one overlay per point, line or polygon part (multi
  parts split). A polygon uses its exterior ring (holes are dropped, with a
  warning); a feature's ``policy``, ``costMultiplier``, ``speedKph``,
  ``projectionDistanceM`` and ``profiles`` fields override the defaults:
  ``no_go`` and 20 m (a polygon covers the roads inside it and ignores the
  distance, which the engine still wants at least 1).
"""

import json

from qgis.core import (
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsFeatureRequest,
    QgsGeometry,
    QgsPointXY,
    QgsProcessingException,
    QgsWkbTypes,
)

MAX_OVERLAYS = 256
MAX_OVERLAY_POINTS = 100000
DEFAULT_POLYGON_PROJECTION_M = 20  # ignored for polygons, but must be at least 1
DEFAULT_LINE_PROJECTION_M = 20
OVERLAY_POLICIES = ("no_go", "slow_go", "warning", "discount", "open")


def wgs84():
    return QgsCoordinateReferenceSystem("EPSG:4326")


def to_wgs84_transform(crs, context_or_project):
    transform_context = context_or_project.transformContext()
    return QgsCoordinateTransform(crs, wgs84(), transform_context)


def geo_point(point):
    """A QgsPointXY in WGS 84 as {"lat", "lng"}."""
    return {"lat": round(point.y(), 7), "lng": round(point.x(), 7)}


def qgs_point(geo):
    return QgsPointXY(float(geo["lng"]), float(geo["lat"]))


def line_geometry(points):
    """A list of {"lat", "lng"} as a line geometry (None when too short)."""
    pts = [qgs_point(p) for p in points]
    if len(pts) < 2:
        return None
    return QgsGeometry.fromPolylineXY(pts)


def straight_line(a, b):
    return QgsGeometry.fromPolylineXY([qgs_point(a), qgs_point(b)])


def multipolygon_geometry(geojson):
    """A GeoJSON MultiPolygon (or Polygon) dict as a geometry."""
    if not geojson:
        return None
    kind = geojson.get("type")
    coords = geojson.get("coordinates") or []
    if kind == "Polygon":
        coords = [coords]
    elif kind != "MultiPolygon":
        return None
    polygons = []
    for polygon in coords:
        rings = []
        for ring in polygon:
            rings.append([QgsPointXY(float(x), float(y)) for x, y in ring])
        if rings:
            polygons.append(rings)
    if not polygons:
        return None
    return QgsGeometry.fromMultiPolygonXY(polygons)


def feature_id_value(feature, id_field):
    if id_field:
        value = feature[id_field]
        if value is None or (hasattr(value, "isNull") and value.isNull()):
            return feature.id()
        return value
    return feature.id()


def representative_point(geometry):
    """The point a feature stands for: itself, a multipoint's first point, or
    a point on the surface of anything else."""
    if geometry is None or geometry.isEmpty():
        return None, False
    if geometry.type() == QgsWkbTypes.PointGeometry:
        if geometry.isMultipart():
            parts = geometry.asMultiPoint()
            return (parts[0] if parts else None), len(parts) > 1
        return geometry.asPoint(), False
    return geometry.pointOnSurface().asPoint(), True


def read_points(source, context, id_field=None, feedback=None, order_field=None, limit=None):
    """Every feature of a point source as (id, {"lat", "lng"}, feature).

    Features without geometry are skipped with a warning. With
    ``order_field`` the points come in that field's ascending order.
    """
    transform = to_wgs84_transform(source.sourceCrs(), context)
    request = QgsFeatureRequest()
    if order_field:
        request.addOrderBy('"{}"'.format(order_field.replace('"', '""')), True)
    points = []
    skipped = 0
    approximated = 0
    for feature in source.getFeatures(request):
        if feedback is not None and feedback.isCanceled():
            break
        point, approx = representative_point(feature.geometry())
        if point is None:
            skipped += 1
            continue
        if approx:
            approximated += 1
        try:
            point = transform.transform(point)
        except Exception:
            skipped += 1
            continue
        points.append((feature_id_value(feature, id_field), geo_point(point), feature))
        if limit is not None and len(points) > limit:
            break
    if feedback is not None:
        if skipped:
            feedback.pushWarning("{} features without a usable point were skipped.".format(skipped))
        if approximated:
            feedback.pushInfo(
                "{} features are not single points; each stands for one point on it.".format(
                    approximated
                )
            )
    return points


def geometry_parts_wgs84(geometry, transform):
    """A geometry's parts, transformed, each as (kind, [QgsPointXY], holes)."""
    geometry = QgsGeometry(geometry)
    geometry.transform(transform)
    kind = geometry.type()
    parts = []
    if kind == QgsWkbTypes.PointGeometry:
        pts = geometry.asMultiPoint() if geometry.isMultipart() else [geometry.asPoint()]
        for p in pts:
            parts.append(("point", [p], 0))
    elif kind == QgsWkbTypes.LineGeometry:
        lines = geometry.asMultiPolyline() if geometry.isMultipart() else [geometry.asPolyline()]
        for line in lines:
            if len(line) >= 2:
                parts.append(("line", line, 0))
    elif kind == QgsWkbTypes.PolygonGeometry:
        polygons = geometry.asMultiPolygon() if geometry.isMultipart() else [geometry.asPolygon()]
        for polygon in polygons:
            if polygon and len(polygon[0]) >= 4:
                parts.append(("polygon", polygon[0], len(polygon) - 1))
    return parts


def polygons_geojson(features, transform):
    """The features' polygons, holes included, as a GeoJSON feature
    collection in WGS 84."""
    out = []
    for feature in features:
        geometry = QgsGeometry(feature.geometry())
        if geometry.isEmpty() or geometry.type() != QgsWkbTypes.PolygonGeometry:
            continue
        geometry.transform(transform)
        out.append({"type": "Feature", "properties": {}, "geometry": json.loads(geometry.asJson())})
    return {"type": "FeatureCollection", "features": out}


def _field_value(feature, names):
    fields = feature.fields()
    for name in names:
        index = fields.lookupField(name)
        if index >= 0:
            value = feature.attribute(index)
            if value is None or (hasattr(value, "isNull") and value.isNull()) or value == "":
                return None
            return value
    return None


def overlays_from_source(
    source,
    context,
    feedback=None,
    policy="no_go",
    projection_m=None,
    speed_kph=None,
    cost_multiplier=None,
    profiles=None,
    selected_only_ids=None,
):
    """A closures (or other overlays) source as a list of RouteOverlay dicts."""
    if source is None:
        return []
    transform = to_wgs84_transform(source.sourceCrs(), context)
    overlays = []
    holes = 0
    total_points = 0
    for feature in source.getFeatures():
        if feedback is not None and feedback.isCanceled():
            break
        if selected_only_ids is not None and feature.id() not in selected_only_ids:
            continue
        geometry = feature.geometry()
        if geometry is None or geometry.isEmpty():
            continue
        feature_policy = _field_value(feature, ["policy"]) or policy
        feature_policy = str(feature_policy).strip().lower()
        if feature_policy not in OVERLAY_POLICIES:
            raise QgsProcessingException(
                "Feature {} has policy '{}'; use one of {}.".format(
                    feature.id(), feature_policy, ", ".join(OVERLAY_POLICIES)
                )
            )
        feature_projection = _field_value(feature, ["projectionDistanceM", "projection_distance_m"])
        feature_speed = _field_value(feature, ["speedKph", "speed_kph"])
        feature_multiplier = _field_value(feature, ["costMultiplier", "cost_multiplier"])
        feature_profiles = _field_value(feature, ["profiles"])
        for kind, pts, hole_count in geometry_parts_wgs84(geometry, transform):
            holes += hole_count
            if feature_projection is not None:
                distance = int(round(float(feature_projection)))
            elif projection_m is not None:
                distance = int(projection_m)
            else:
                distance = (
                    DEFAULT_POLYGON_PROJECTION_M if kind == "polygon" else DEFAULT_LINE_PROJECTION_M
                )
            ring = list(pts)
            if kind == "polygon" and len(ring) > 1 and ring[0] == ring[-1]:
                ring = ring[:-1]
            overlay = {
                "geometryKind": kind,
                "points": [geo_point(p) for p in ring],
                "policy": feature_policy,
                "projectionDistanceM": distance,
            }
            speed = feature_speed if feature_speed is not None else speed_kph
            if speed is not None and feature_policy in ("discount", "open"):
                overlay["speedKph"] = float(speed)
            multiplier = feature_multiplier if feature_multiplier is not None else cost_multiplier
            if multiplier is not None and feature_policy in ("slow_go", "discount"):
                overlay["costMultiplier"] = float(multiplier)
            chosen_profiles = feature_profiles if feature_profiles is not None else profiles
            if chosen_profiles:
                if isinstance(chosen_profiles, str):
                    chosen_profiles = [p.strip() for p in chosen_profiles.split(",") if p.strip()]
                overlay["profiles"] = list(chosen_profiles)
            total_points += len(overlay["points"])
            overlays.append(overlay)
    if holes and feedback is not None:
        feedback.pushWarning(
            "{} polygon holes were dropped: an overlay polygon is its outer ring.".format(holes)
        )
    if len(overlays) > MAX_OVERLAYS:
        raise QgsProcessingException(
            "The overlay layer has {} parts, more than the {} a request may carry. "
            "Dissolve it (Vector > Geoprocessing > Dissolve) or simplify it first.".format(
                len(overlays), MAX_OVERLAYS
            )
        )
    if total_points > MAX_OVERLAY_POINTS:
        raise QgsProcessingException(
            "The overlay layer has {} vertices, more than the {} a request may carry. "
            "Simplify it first.".format(total_points, MAX_OVERLAY_POINTS)
        )
    return overlays


def traffic_rules_from_source(source, context, feedback=None):
    """A layer or table of traffic speed rules as a list of rule dicts.

    Fields are the CSV columns of a traffic speeds file (``factor`` or
    ``speed_kph``, ``road_class``, ``highway``, ``osm_way_id``,
    ``direction``, ``profiles``, ``days``, ``start``, ``end``, ``id``); a
    feature's geometry, when it has one, is the area or line the rule covers
    (a multi-part feature gives one rule per part), with
    ``projectionDistanceM`` from a field of that name (default 20 m). A table
    without geometry (a CSV file added as a layer) gives rules that select
    roads by their fields alone."""
    from . import traffic

    transform = to_wgs84_transform(source.sourceCrs(), context)
    names = [field.name() for field in source.fields()]
    rules = []
    for feature in source.getFeatures():
        if feedback is not None and feedback.isCanceled():
            break
        values = {}
        for name, value in zip(names, feature.attributes()):
            if value is None or (hasattr(value, "isNull") and value.isNull()):
                continue
            values[name] = value
        rule = traffic.rule_from_values(values, "feature {}".format(feature.id()))
        geometry = feature.geometry()
        if geometry is None or geometry.isEmpty():
            rules.append(rule)
            continue
        projection = _field_value(feature, ["projectionDistanceM", "projection_distance_m"])
        for kind, pts, _ in geometry_parts_wgs84(geometry, transform):
            ring = list(pts)
            if kind == "polygon" and len(ring) > 1 and ring[0] == ring[-1]:
                ring = ring[:-1]
            part = dict(rule)
            part["geometry"] = {"kind": kind, "points": [geo_point(p) for p in ring]}
            if projection is not None:
                part["geometry"]["projectionDistanceM"] = int(round(float(projection)))
            rules.append(part)
    return rules


def chunks(items, size):
    for start in range(0, len(items), size):
        yield start, items[start : start + size]
