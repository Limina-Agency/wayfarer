"""Network analysis: OD matrices, nearest facilities, service areas, reach
from an area, and the order to visit stops in."""

from qgis.core import (
    QgsFeature,
    QgsGeometry,
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingParameterDefinition,
    QgsProcessingParameterEnum,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterField,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
    QgsWkbTypes,
)

from .. import geo
from .base import (
    WayfarerAlgorithm,
    double_field,
    fields_of,
    id_field_like,
    int_field,
    minutes,
    parse_number_list,
    string_field,
)
from .alg_routes import route_request

MAX_MATRIX_CELLS = 250000
MAX_NEAREST_TARGETS = 10000
MAX_ISOCHRONE_ORIGINS = 64
MAX_CONTOURS = 16
MAX_TRIP_STOPS = 12


def metric_contours(values, metric):
    """Contour values from the user's units (minutes, km) to the engine's."""
    if metric == "time_seconds":
        return [round(v * 60.0, 3) for v in values]
    if metric == "distance_m":
        return [round(v * 1000.0, 3) for v in values]
    return values


METRICS = [("time_seconds", "Travel time (minutes)"), ("distance_m", "Distance (km)"), ("cost", "Route cost")]


class OdMatrix(WayfarerAlgorithm):
    NAME = "od_matrix"
    DISPLAY = "OD matrix"
    GROUP = "analysis"
    HELP = (
        "Travel time, distance and route cost from every origin to every "
        "destination, as a long table: one row per pair (sourceId, targetId, "
        "status, distanceM, durationS, minutes, cost). Unreachable pairs keep "
        "their row with an empty time and the reason in 'status' "
        "(unreachable, no_candidate, failed).\n\n"
        "Leave the destinations empty for a square matrix between the origins. "
        "Large matrices are split into requests of up to 250,000 cells. With "
        "'Straight lines' each row gets a line from origin to destination, for "
        "flow maps."
    )

    SOURCES = "SOURCES"
    SOURCE_ID = "SOURCE_ID"
    TARGETS = "TARGETS"
    TARGET_ID = "TARGET_ID"
    GEOMETRY = "GEOMETRY"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.SOURCES, self.tr("Origins"), [QgsProcessing.TypeVectorPoint])
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.SOURCE_ID, self.tr("Origin id field"), parentLayerParameterName=self.SOURCES, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.TARGETS,
                self.tr("Destinations (empty: the origins)"),
                [QgsProcessing.TypeVectorPoint],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.TARGET_ID,
                self.tr("Destination id field"),
                parentLayerParameterName=self.TARGETS,
                optional=True,
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.GEOMETRY,
                self.tr("Output geometry"),
                options=[self.tr("None (table)"), self.tr("Straight lines")],
                defaultValue=0,
            )
        )
        self.add_overlay_parameters()
        self.add_routing_options()
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.OUTPUT, self.tr("OD matrix"), QgsProcessing.TypeVector)
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        sources_src = self.parameterAsSource(parameters, self.SOURCES, context)
        source_id = self.parameterAsString(parameters, self.SOURCE_ID, context) or None
        targets_src = self.parameterAsSource(parameters, self.TARGETS, context)
        target_id = self.parameterAsString(parameters, self.TARGET_ID, context) or None
        sources = geo.read_points(sources_src, context, source_id, feedback)
        if targets_src is None:
            targets_src, target_id, targets = sources_src, source_id, sources
        else:
            targets = geo.read_points(targets_src, context, target_id, feedback)
        if not sources or not targets:
            raise QgsProcessingException(self.tr("Both layers need at least one point."))
        if len(targets) > MAX_MATRIX_CELLS:
            raise QgsProcessingException(
                self.tr("{} destinations; a matrix request takes at most {} cells.").format(
                    len(targets), MAX_MATRIX_CELLS
                )
            )
        lines = self.parameterAsEnum(parameters, self.GEOMETRY, context) == 1
        base = self.base_request(parameters, context, feedback)
        base["includeEdgeIds"] = False
        base["targets"] = [p for _, p, _ in targets]
        fields = fields_of(
            id_field_like(sources_src, source_id, "sourceId"),
            id_field_like(targets_src, target_id, "targetId"),
            string_field("status"),
            double_field("distanceM"),
            double_field("durationS"),
            double_field("minutes"),
            double_field("cost"),
        )
        sink, dest = self.sink(
            parameters,
            self.OUTPUT,
            context,
            fields,
            QgsWkbTypes.LineString if lines else QgsWkbTypes.NoGeometry,
        )
        rows_per_request = max(1, MAX_MATRIX_CELLS // len(targets))
        total = len(sources) * len(targets)
        done = 0
        reachable = 0
        for offset, rows in geo.chunks(sources, rows_per_request):
            request = dict(base)
            request["sources"] = [p for _, p, _ in rows]
            result = self.must_call(feedback, package.matrix, request)
            for cell in result["cells"]:
                sid, spoint, _ = rows[cell["sourceIndex"]]
                tid, tpoint, _ = targets[cell["targetIndex"]]
                feature = QgsFeature(fields)
                feature["sourceId"] = sid
                feature["targetId"] = tid
                feature["status"] = cell["status"]
                if cell["status"] == "reachable":
                    reachable += 1
                    feature["distanceM"] = round(cell["distanceM"], 1)
                    feature["durationS"] = round(cell["durationS"], 1)
                    feature["minutes"] = minutes(cell["durationS"])
                    feature["cost"] = round(cell["cost"], 2)
                if lines and spoint != tpoint:
                    feature.setGeometry(geo.straight_line(spoint, tpoint))
                self.add_feature(sink, feature)
            done += len(rows) * len(targets)
            feedback.setProgress(100.0 * done / total)
        feedback.pushInfo(self.tr("{} of {} pairs reachable.").format(reachable, total))
        return {self.OUTPUT: dest}


class NearestFacilities(WayfarerAlgorithm):
    NAME = "nearest_facilities"
    DISPLAY = "Nearest facilities"
    GROUP = "analysis"
    HELP = (
        "For each point of the first layer (incidents, villages, addresses), the "
        "k facilities (hospitals, fire stations, shelters) cheapest to reach by "
        "road, cheapest first: sourceId, targetId, rank (1 is nearest), cost, "
        "distanceM, durationS, minutes.\n\n"
        "Direction matters on one-way streets: 'From the facility' is how an "
        "ambulance or fire engine gets there; 'To the facility' is how people "
        "get to a hospital or shelter. The output line can follow the road "
        "(one route per hit) or be a straight line."
    )

    INCIDENTS = "INCIDENTS"
    INCIDENT_ID = "INCIDENT_ID"
    FACILITIES = "FACILITIES"
    FACILITY_ID = "FACILITY_ID"
    K = "K"
    DIRECTION = "DIRECTION"
    GEOMETRY = "GEOMETRY"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.INCIDENTS, self.tr("Incidents or demand points"), [QgsProcessing.TypeVectorPoint]
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.INCIDENT_ID, self.tr("Incident id field"), parentLayerParameterName=self.INCIDENTS, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.FACILITIES, self.tr("Facilities"), [QgsProcessing.TypeVectorPoint]
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.FACILITY_ID,
                self.tr("Facility id field"),
                parentLayerParameterName=self.FACILITIES,
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.K, self.tr("Facilities per incident"), type=QgsProcessingParameterNumber.Integer, minValue=1, defaultValue=1
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.DIRECTION,
                self.tr("Travel direction"),
                options=[self.tr("From the facility to the incident"), self.tr("From the incident to the facility")],
                defaultValue=0,
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.GEOMETRY,
                self.tr("Output geometry"),
                options=[self.tr("Route along the roads"), self.tr("Straight line"), self.tr("None (table)")],
                defaultValue=0,
            )
        )
        self.add_overlay_parameters()
        self.add_routing_options()
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.OUTPUT, self.tr("Nearest facilities"), QgsProcessing.TypeVector)
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        inc_src = self.parameterAsSource(parameters, self.INCIDENTS, context)
        inc_id = self.parameterAsString(parameters, self.INCIDENT_ID, context) or None
        fac_src = self.parameterAsSource(parameters, self.FACILITIES, context)
        fac_id = self.parameterAsString(parameters, self.FACILITY_ID, context) or None
        incidents = geo.read_points(inc_src, context, inc_id, feedback)
        facilities = geo.read_points(fac_src, context, fac_id, feedback)
        if not incidents or not facilities:
            raise QgsProcessingException(self.tr("Both layers need at least one point."))
        if len(facilities) > MAX_NEAREST_TARGETS:
            raise QgsProcessingException(
                self.tr("{} facilities; a request takes at most {}.").format(len(facilities), MAX_NEAREST_TARGETS)
            )
        k = min(self.parameterAsInt(parameters, self.K, context), len(facilities))
        from_facility = self.parameterAsEnum(parameters, self.DIRECTION, context) == 0
        geometry_mode = self.parameterAsEnum(parameters, self.GEOMETRY, context)
        base = self.base_request(parameters, context, feedback)
        request_base = dict(base)
        request_base.update(
            {
                "targets": [p for _, p, _ in facilities],
                "k": k,
                "direction": "to_source" if from_facility else "from_source",
                "includeEdgeIds": False,
            }
        )
        fields = fields_of(
            id_field_like(inc_src, inc_id, "sourceId"),
            id_field_like(fac_src, fac_id, "targetId"),
            int_field("rank"),
            double_field("cost"),
            double_field("distanceM"),
            double_field("durationS"),
            double_field("minutes"),
            string_field("error"),
        )
        wkb = QgsWkbTypes.NoGeometry if geometry_mode == 2 else QgsWkbTypes.LineString
        sink, dest = self.sink(parameters, self.OUTPUT, context, fields, wkb)
        missing = 0
        for number, (iid, ipoint, _) in enumerate(incidents):
            if feedback.isCanceled():
                break
            request = dict(request_base)
            request["source"] = ipoint
            result, error = self.try_call(feedback, package.nearest, request)
            hits = result["hits"] if error is None else []
            if not hits:
                missing += 1
                if error is not None:
                    feedback.pushWarning(self.tr("Incident {}: {}").format(iid, error))
                unmatched = QgsFeature(fields)
                unmatched["sourceId"] = iid
                unmatched["error"] = error.code if error is not None else "unreachable"
                self.add_feature(sink, unmatched)
            for rank, hit in enumerate(hits, start=1):
                fid, fpoint, _ = facilities[hit["targetIndex"]]
                feature = QgsFeature(fields)
                feature["sourceId"] = iid
                feature["targetId"] = fid
                feature["rank"] = rank
                feature["cost"] = round(hit["cost"], 2)
                feature["distanceM"] = round(hit["distanceM"], 1)
                feature["durationS"] = round(hit["durationS"], 1)
                feature["minutes"] = minutes(hit["durationS"])
                if geometry_mode == 1:
                    feature.setGeometry(
                        geo.straight_line(fpoint, ipoint) if from_facility else geo.straight_line(ipoint, fpoint)
                    )
                elif geometry_mode == 0:
                    pts = [fpoint, ipoint] if from_facility else [ipoint, fpoint]
                    route, route_error = self.try_call(feedback, package.route, route_request(base, pts))
                    if route is not None:
                        line = geo.line_geometry(route.get("geometry") or [])
                        if line is not None:
                            feature.setGeometry(line)
                self.add_feature(sink, feature)
            feedback.setProgress(100.0 * (number + 1) / len(incidents))
        if missing:
            feedback.pushWarning(self.tr("{} incidents had no facility within reach.").format(missing))
        return {self.OUTPUT: dest}


def add_polygon_parameters(alg):
    for name, label, default, minimum, maximum in (
        ("RESOLUTION", "Polygon grid cell size in metres (0: automatic)", 0.0, 0.0, 10000.0),
        ("SPREAD", "How far polygons reach off the roads, metres (0: automatic)", 0.0, 0.0, 10000.0),
        ("DENOISE", "Drop polygon parts smaller than this share of the largest (0 to 1)", 0.0, 0.0, 1.0),
        ("MAX_EDGES", "Search budget: most edges to examine (0: no limit)", 0.0, 0.0, 1e9),
    ):
        param = QgsProcessingParameterNumber(
            name,
            alg.tr(label),
            type=QgsProcessingParameterNumber.Double,
            minValue=minimum,
            maxValue=maximum,
            defaultValue=default,
        )
        param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
        alg.addParameter(param)


def polygon_options(alg, parameters, context):
    options = {}
    resolution = alg.parameterAsDouble(parameters, "RESOLUTION", context)
    spread = alg.parameterAsDouble(parameters, "SPREAD", context)
    denoise = alg.parameterAsDouble(parameters, "DENOISE", context)
    if resolution:
        options["resolutionM"] = max(2.0, resolution)
    if spread:
        options["spreadM"] = spread
    if denoise:
        options["denoise"] = denoise
    return options


def apply_budget(alg, parameters, context, request):
    budget = int(alg.parameterAsDouble(parameters, "MAX_EDGES", context))
    if budget:
        request["maxExpansionEdgeCount"] = budget


def contour_fields(id_def):
    return fields_of(
        id_def,
        string_field("metric"),
        double_field("contour"),
        double_field("minutes"),
        string_field("direction"),
        int_field("truncated"),
        string_field("error"),
    )


def write_failure(alg, sink, fields, id_name, id_value, error):
    """A failed origin as a feature without geometry, its reason in 'error'
    (as the CLI's GIS output reports batch failures)."""
    feature = QgsFeature(fields)
    feature[id_name] = id_value
    feature["error"] = error.code
    alg.add_feature(sink, feature)


def write_buckets(alg, sink, fields, id_name, id_value, result, direction):
    """Writes an isochrone result's buckets, largest contour first, so that
    smaller ones draw on top."""
    buckets = sorted(result.get("buckets") or [], key=lambda b: -float(b["contour"]))
    for bucket in buckets:
        geometry = geo.multipolygon_geometry(bucket.get("polygon"))
        feature = QgsFeature(fields)
        feature[id_name] = id_value
        feature["metric"] = bucket["metric"]
        feature["contour"] = bucket["contour"]
        if bucket["metric"] == "time_seconds":
            feature["minutes"] = minutes(bucket["contour"])
        feature["direction"] = direction
        feature["truncated"] = 1 if result.get("truncated") else 0
        if geometry is not None:
            feature.setGeometry(geometry)
        alg.add_feature(sink, feature)


class ServiceAreas(WayfarerAlgorithm):
    NAME = "service_areas"
    DISPLAY = "Service areas (isochrones)"
    GROUP = "analysis"
    HELP = (
        "Areas reachable within travel times or distances of each point (or of "
        "all points together), drawn as polygons around the roads reached.\n\n"
        "Contours are a comma-separated list in minutes or kilometres, up to 16. "
        "'Reverse' measures travel to the points instead of from them (where "
        "could someone have come from, or who reaches a shelter in time). "
        "'All points together' draws everywhere within reach of any point, "
        "such as coverage of a set of ambulance stations, up to 64 points per "
        "request (more are combined by union).\n\n"
        "Output fields: originId (empty when combined), metric, contour (seconds, "
        "metres or cost), minutes, direction, truncated (1 when the search "
        "budget cut it short)."
    )

    INPUT = "INPUT"
    ID_FIELD = "ID_FIELD"
    CONTOURS = "CONTOURS"
    METRIC = "METRIC"
    DIRECTION = "DIRECTION"
    MODE = "MODE"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.INPUT, self.tr("Points"), [QgsProcessing.TypeVectorPoint])
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.ID_FIELD, self.tr("Id field"), parentLayerParameterName=self.INPUT, optional=True
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.METRIC, self.tr("Measure"), options=[self.tr(l) for _, l in METRICS], defaultValue=0
            )
        )
        self.addParameter(
            QgsProcessingParameterString(
                self.CONTOURS, self.tr("Contours (comma-separated, in minutes or km)"), defaultValue="5,10,15"
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.DIRECTION,
                self.tr("Direction"),
                options=[self.tr("From the points"), self.tr("To the points (reverse)")],
                defaultValue=0,
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.MODE,
                self.tr("Areas"),
                options=[self.tr("One set per point"), self.tr("All points together")],
                defaultValue=0,
            )
        )
        self.add_overlay_parameters()
        self.add_routing_options()
        add_polygon_parameters(self)
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.OUTPUT, self.tr("Service areas"), QgsProcessing.TypeVectorPolygon)
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        source = self.parameterAsSource(parameters, self.INPUT, context)
        id_field = self.parameterAsString(parameters, self.ID_FIELD, context) or None
        points = geo.read_points(source, context, id_field, feedback)
        if not points:
            raise QgsProcessingException(self.tr("The point layer is empty."))
        metric = METRICS[self.parameterAsEnum(parameters, self.METRIC, context)][0]
        values = parse_number_list(self.parameterAsString(parameters, self.CONTOURS, context), self.tr("Contour"))
        if len(values) > MAX_CONTOURS:
            raise QgsProcessingException(self.tr("At most {} contours.").format(MAX_CONTOURS))
        direction = "reverse" if self.parameterAsEnum(parameters, self.DIRECTION, context) == 1 else "forward"
        together = self.parameterAsEnum(parameters, self.MODE, context) == 1
        base = self.base_request(parameters, context, feedback)
        base["contours"] = [{"contour": c, "metric": metric} for c in metric_contours(values, metric)]
        base["polygons"] = polygon_options(self, parameters, context)
        base["includeEdgeIds"] = False
        base["direction"] = direction
        if metric == "time_seconds":
            base["order"] = "time"
        apply_budget(self, parameters, context, base)
        fields = contour_fields(id_field_like(source, id_field, "originId"))
        sink, dest = self.sink(parameters, self.OUTPUT, context, fields, QgsWkbTypes.MultiPolygon)
        if not together:
            for number, (pid, point, _) in enumerate(points):
                if feedback.isCanceled():
                    break
                request = dict(base)
                request["origin"] = point
                result, error = self.try_call(feedback, package.isochrone, request)
                if error is not None:
                    feedback.pushWarning(self.tr("Point {}: {}").format(pid, error))
                    write_failure(self, sink, fields, "originId", pid, error)
                    continue
                write_buckets(self, sink, fields, "originId", pid, result, direction)
                feedback.setProgress(100.0 * (number + 1) / len(points))
            return {self.OUTPUT: dest}
        # Together: one request per 64 origins, unioned per contour.
        merged = {}
        truncated = False
        groups = list(geo.chunks(points, MAX_ISOCHRONE_ORIGINS))
        for number, (_, group) in enumerate(groups):
            request = dict(base)
            request["origin"] = group[0][1]
            if len(group) > 1:
                request["origins"] = [{"point": p} for _, p, _ in group[1:]]
            result = self.must_call(feedback, package.isochrone, request)
            truncated = truncated or bool(result.get("truncated"))
            for bucket in result.get("buckets") or []:
                geometry = geo.multipolygon_geometry(bucket.get("polygon"))
                key = (bucket["metric"], float(bucket["contour"]))
                if geometry is not None:
                    merged.setdefault(key, []).append(geometry)
            feedback.setProgress(90.0 * (number + 1) / len(groups))
        for (metric_name, contour) in sorted(merged, key=lambda k: -k[1]):
            parts = merged[(metric_name, contour)]
            geometry = parts[0] if len(parts) == 1 else QgsGeometry.unaryUnion(parts)
            feature = QgsFeature(fields)
            feature["metric"] = metric_name
            feature["contour"] = contour
            if metric_name == "time_seconds":
                feature["minutes"] = minutes(contour)
            feature["direction"] = direction
            feature["truncated"] = 1 if truncated else 0
            feature.setGeometry(geometry)
            self.add_feature(sink, feature)
        return {self.OUTPUT: dest}


class AreaReach(WayfarerAlgorithm):
    NAME = "area_reach"
    DISPLAY = "Service areas from polygons"
    GROUP = "analysis"
    HELP = (
        "Like service areas, but from an area instead of a point: how far one "
        "gets from a flooded district, a park or a search sector, or with "
        "'Reverse', how soon one reaches it. Each polygon's outer ring is the "
        "area; holes are ignored."
    )

    INPUT = "INPUT"
    ID_FIELD = "ID_FIELD"
    CONTOURS = "CONTOURS"
    METRIC = "METRIC"
    DIRECTION = "DIRECTION"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.INPUT, self.tr("Areas"), [QgsProcessing.TypeVectorPolygon])
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.ID_FIELD, self.tr("Id field"), parentLayerParameterName=self.INPUT, optional=True
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.METRIC, self.tr("Measure"), options=[self.tr(l) for _, l in METRICS], defaultValue=0
            )
        )
        self.addParameter(
            QgsProcessingParameterString(
                self.CONTOURS, self.tr("Contours (comma-separated, in minutes or km)"), defaultValue="5,10,15"
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.DIRECTION,
                self.tr("Direction"),
                options=[self.tr("From the area"), self.tr("To the area (reverse)")],
                defaultValue=0,
            )
        )
        self.add_overlay_parameters()
        self.add_routing_options(snap=False)
        add_polygon_parameters(self)
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.OUTPUT, self.tr("Reach from areas"), QgsProcessing.TypeVectorPolygon)
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        source = self.parameterAsSource(parameters, self.INPUT, context)
        id_field = self.parameterAsString(parameters, self.ID_FIELD, context) or None
        metric = METRICS[self.parameterAsEnum(parameters, self.METRIC, context)][0]
        values = parse_number_list(self.parameterAsString(parameters, self.CONTOURS, context), self.tr("Contour"))
        if len(values) > MAX_CONTOURS:
            raise QgsProcessingException(self.tr("At most {} contours.").format(MAX_CONTOURS))
        direction = "reverse" if self.parameterAsEnum(parameters, self.DIRECTION, context) == 1 else "forward"
        base = self.base_request(parameters, context, feedback)
        base["contours"] = [{"contour": c, "metric": metric} for c in metric_contours(values, metric)]
        base["polygons"] = polygon_options(self, parameters, context)
        base["includeEdgeIds"] = False
        base["direction"] = direction
        if metric == "time_seconds":
            base["order"] = "time"
        apply_budget(self, parameters, context, base)
        fields = contour_fields(id_field_like(source, id_field, "areaId"))
        sink, dest = self.sink(parameters, self.OUTPUT, context, fields, QgsWkbTypes.MultiPolygon)
        transform = geo.to_wgs84_transform(source.sourceCrs(), context)
        count = source.featureCount() or 1
        for number, feature in enumerate(source.getFeatures()):
            if feedback.isCanceled():
                break
            area_id = geo.feature_id_value(feature, id_field)
            parts = [p for p in geo.geometry_parts_wgs84(feature.geometry(), transform) if p[0] == "polygon"]
            if not parts:
                continue
            # The largest part is the area.
            ring = max(parts, key=lambda p: len(p[1]))[1]
            ring = ring[:-1] if len(ring) > 1 and ring[0] == ring[-1] else ring
            if len(ring) > 4096:
                simplified = QgsGeometry.fromPolygonXY([ring + [ring[0]]])
                tolerance = 1e-5
                while len(ring) > 4096:
                    ring = simplified.simplify(tolerance).asPolygon()[0][:-1]
                    tolerance *= 2
                feedback.pushInfo(self.tr("Area {} simplified to {} points.").format(area_id, len(ring)))
            request = dict(base)
            request["area"] = [geo.geo_point(p) for p in ring]
            result, error = self.try_call(feedback, package.area_isochrone, request)
            if error is not None:
                feedback.pushWarning(self.tr("Area {}: {}").format(area_id, error))
                write_failure(self, sink, fields, "areaId", area_id, error)
                continue
            write_buckets(self, sink, fields, "areaId", area_id, result, direction)
            feedback.setProgress(100.0 * (number + 1) / count)
        return {self.OUTPUT: dest}


class OptimizeTrip(WayfarerAlgorithm):
    NAME = "optimize_trip"
    DISPLAY = "Best order to visit stops"
    GROUP = "routing"
    HELP = (
        "Finds the order to visit up to 12 stops that costs least (exact, not "
        "a heuristic): a day of inspections, sampling sites or deliveries. The "
        "first stop (by the order field, else feature order) is the start unless "
        "'Start anywhere' is chosen; the trip can end at the last stop, "
        "anywhere, or back at the start.\n\n"
        "Outputs the stops with their visiting sequence (1-based), and one line "
        "per leg along the roads."
    )

    INPUT = "INPUT"
    ID_FIELD = "ID_FIELD"
    ORDER_FIELD = "ORDER_FIELD"
    START = "START"
    END = "END"
    METRIC = "METRIC"
    STOPS = "STOPS"
    LEGS = "LEGS"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.INPUT, self.tr("Stops (2 to 12)"), [QgsProcessing.TypeVectorPoint])
        )
        self.addParameter(
            QgsProcessingParameterField(self.ID_FIELD, self.tr("Stop id field"), parentLayerParameterName=self.INPUT, optional=True)
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.ORDER_FIELD,
                self.tr("Order field (decides the first and last stop)"),
                parentLayerParameterName=self.INPUT,
                optional=True,
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.START,
                self.tr("Start"),
                options=[self.tr("At the first stop"), self.tr("Anywhere")],
                defaultValue=0,
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.END,
                self.tr("End"),
                options=[self.tr("At the last stop"), self.tr("Anywhere"), self.tr("Back at the start")],
                defaultValue=2,
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.METRIC,
                self.tr("Minimise"),
                options=[self.tr("Route cost"), self.tr("Travel time"), self.tr("Distance")],
                defaultValue=1,
            )
        )
        self.add_overlay_parameters()
        self.add_routing_options()
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.STOPS, self.tr("Ordered stops"), QgsProcessing.TypeVectorPoint)
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.LEGS, self.tr("Trip legs"), QgsProcessing.TypeVectorLine)
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        source = self.parameterAsSource(parameters, self.INPUT, context)
        id_field = self.parameterAsString(parameters, self.ID_FIELD, context) or None
        order_field = self.parameterAsString(parameters, self.ORDER_FIELD, context) or None
        stops = geo.read_points(source, context, id_field, feedback, order_field=order_field)
        if len(stops) < 2:
            raise QgsProcessingException(self.tr("Give at least two stops."))
        if len(stops) > MAX_TRIP_STOPS:
            raise QgsProcessingException(
                self.tr("{} stops; the exact solver takes at most {}.").format(len(stops), MAX_TRIP_STOPS)
            )
        base = self.base_request(parameters, context, feedback)
        request = dict(base)
        request["stops"] = [p for _, p, _ in stops]
        request["start"] = ["first", "any"][self.parameterAsEnum(parameters, self.START, context)]
        request["end"] = ["last", "any", "return_to_start"][self.parameterAsEnum(parameters, self.END, context)]
        request["metric"] = ["cost", "time_seconds", "distance_m"][self.parameterAsEnum(parameters, self.METRIC, context)]
        request["includeEdgeIds"] = False
        result = self.must_call(feedback, package.optimize_trip, request)

        stop_fields = fields_of(id_field_like(source, id_field, "stopId"), int_field("sequence"))
        stop_sink, stops_dest = self.sink(parameters, self.STOPS, context, stop_fields, QgsWkbTypes.Point)
        for sequence, index in enumerate(result["order"], start=1):
            sid, point, _ = stops[index]
            feature = QgsFeature(stop_fields)
            feature["stopId"] = sid
            feature["sequence"] = sequence
            feature.setGeometry(QgsGeometry.fromPointXY(geo.qgs_point(point)))
            self.add_feature(stop_sink, feature)

        leg_fields = fields_of(
            int_field("sequence"),
            id_field_like(source, id_field, "fromId"),
            id_field_like(source, id_field, "toId"),
            double_field("cost"),
            double_field("distanceM"),
            double_field("durationS"),
            double_field("minutes"),
        )
        leg_sink, legs_dest = self.sink(parameters, self.LEGS, context, leg_fields, QgsWkbTypes.LineString)
        for sequence, leg in enumerate(result["legs"], start=1):
            fid, fpoint, _ = stops[leg["fromIndex"]]
            tid, tpoint, _ = stops[leg["toIndex"]]
            feature = QgsFeature(leg_fields)
            feature["sequence"] = sequence
            feature["fromId"] = fid
            feature["toId"] = tid
            feature["cost"] = round(leg["cost"], 2)
            feature["distanceM"] = round(leg["distanceM"], 1)
            feature["durationS"] = round(leg["durationS"], 1)
            feature["minutes"] = minutes(leg["durationS"])
            route, _ = self.try_call(feedback, package.route, route_request(base, [fpoint, tpoint]))
            if route is not None:
                line = geo.line_geometry(route.get("geometry") or [])
                if line is not None:
                    feature.setGeometry(line)
            self.add_feature(leg_sink, feature)
        feedback.pushInfo(
            self.tr("Trip: {:.1f} km, {:.0f} minutes.").format(result["distanceM"] / 1000.0, result["durationS"] / 60.0)
        )
        return {self.STOPS: stops_dest, self.LEGS: legs_dest}
