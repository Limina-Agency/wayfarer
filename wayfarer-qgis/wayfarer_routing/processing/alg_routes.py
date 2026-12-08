"""Shortest paths: through the points of one layer, or between two layers."""

from qgis.core import (
    QgsFeature,
    QgsProcessing,
    QgsProcessingParameterEnum,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterField,
    QgsProcessingParameterNumber,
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
    string_field,
)

MAX_LOCATIONS = 34


def route_request(base, points, alternatives=0):
    request = dict(base)
    request["locations"] = [{"point": p} for p in points]
    request["include"] = []
    if alternatives:
        options = dict(request.get("options") or {})
        options["alternatives"] = dict(options.get("alternatives") or {})
        options["alternatives"]["requestedAlternativeCount"] = int(alternatives)
        request["options"] = options
    return request


def route_variants(result):
    """The best route and any alternatives, as dicts with geometry and totals."""
    variants = [result]
    alternatives = result.get("alternatives")
    if isinstance(alternatives, dict):
        variants.extend(alternatives.get("computed") or [])
    return variants


class RouteThroughPoints(WayfarerAlgorithm):
    NAME = "route_through_points"
    DISPLAY = "Route through points (one layer)"
    GROUP = "routing"
    HELP = (
        "Routes through the points of a layer in order: by the order field if "
        "given, else in feature order. With a group field, each group's points "
        "make their own route (one route per vehicle, team or day).\n\n"
        "A route takes up to 34 points per request; longer sequences are routed "
        "in pieces and joined. Closures and other overlays from a layer change "
        "the roads for this run only."
    )

    INPUT = "INPUT"
    ORDER_FIELD = "ORDER_FIELD"
    GROUP_FIELD = "GROUP_FIELD"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.INPUT, self.tr("Points"), [QgsProcessing.TypeVectorPoint]
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.ORDER_FIELD, self.tr("Order field"), parentLayerParameterName=self.INPUT, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.GROUP_FIELD,
                self.tr("Group field (one route per value)"),
                parentLayerParameterName=self.INPUT,
                optional=True,
            )
        )
        self.add_profile_parameter()
        self.add_overlay_parameters()
        self.add_routing_options()
        self.addParameter(
            QgsProcessingParameterFeatureSink(
                self.OUTPUT, self.tr("Routes"), QgsProcessing.TypeVectorLine
            )
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        source = self.parameterAsSource(parameters, self.INPUT, context)
        order_field = self.parameterAsString(parameters, self.ORDER_FIELD, context) or None
        group_field = self.parameterAsString(parameters, self.GROUP_FIELD, context) or None
        base = self.base_request(parameters, context, feedback)
        points = geo.read_points(source, context, None, feedback, order_field=order_field)
        groups = {}
        order = []
        for _, point, feature in points:
            key = feature[group_field] if group_field else None
            if key not in groups:
                groups[key] = []
                order.append(key)
            groups[key].append(point)
        group_def = id_field_like(source, group_field, "group") if group_field else string_field("group")
        fields = fields_of(
            group_def,
            int_field("pointCount"),
            string_field("status"),
            double_field("distanceM"),
            double_field("durationS"),
            double_field("minutes"),
            double_field("cost"),
        )
        sink, dest = self.sink(parameters, self.OUTPUT, context, fields, QgsWkbTypes.LineString)
        for number, key in enumerate(order):
            if feedback.isCanceled():
                break
            pts = groups[key]
            feature = QgsFeature(fields)
            feature["group"] = key
            feature["pointCount"] = len(pts)
            if len(pts) < 2:
                feature["status"] = "too_few_points"
                self.add_feature(sink, feature)
                continue
            geometry = []
            distance = duration = cost = 0.0
            status = "ok"
            # Pieces of up to 34 points that share their end points.
            start = 0
            while start < len(pts) - 1:
                piece = pts[start : start + MAX_LOCATIONS]
                result, error = self.try_call(feedback, package.route, route_request(base, piece))
                if error is not None:
                    status = error.code
                    feedback.pushWarning(
                        self.tr("Route {} failed: {}").format(key if group_field else number + 1, error)
                    )
                    break
                g = result.get("geometry") or []
                geometry.extend(g if not geometry else g[1:])
                distance += result["distanceM"]
                duration += result["durationS"]
                cost += result["cost"]
                start += MAX_LOCATIONS - 1
            feature["status"] = status
            if status == "ok":
                feature["distanceM"] = round(distance, 1)
                feature["durationS"] = round(duration, 1)
                feature["minutes"] = minutes(duration)
                feature["cost"] = round(cost, 2)
                line = geo.line_geometry(geometry)
                if line is not None:
                    feature.setGeometry(line)
            self.add_feature(sink, feature)
            feedback.setProgress(100.0 * (number + 1) / max(1, len(order)))
        return {self.OUTPUT: dest}


class RoutesBetweenLayers(WayfarerAlgorithm):
    NAME = "routes_between_layers"
    DISPLAY = "Shortest paths between two layers"
    GROUP = "routing"
    HELP = (
        "Routes from the points of a start layer to the points of an end layer: "
        "row by row (the first start to the first end, and so on), or from every "
        "start to every end. Each route is a line with its distance, travel time "
        "and cost; a pair with no route is kept without geometry, with the reason "
        "in 'status' (no_path, no_candidate, disconnected).\n\n"
        "Up to three alternative routes per pair can be asked for. For travel "
        "times alone between many points, the OD matrix algorithm is much faster."
    )

    START = "START"
    START_ID = "START_ID"
    END = "END"
    END_ID = "END_ID"
    MODE = "MODE"
    ALTERNATIVES = "ALTERNATIVES"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.START, self.tr("Start points"), [QgsProcessing.TypeVectorPoint])
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.START_ID, self.tr("Start id field"), parentLayerParameterName=self.START, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(self.END, self.tr("End points"), [QgsProcessing.TypeVectorPoint])
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.END_ID, self.tr("End id field"), parentLayerParameterName=self.END, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.MODE,
                self.tr("Pairs"),
                options=[self.tr("Row by row"), self.tr("Every start to every end")],
                defaultValue=0,
            )
        )
        self.add_profile_parameter()
        alternatives = QgsProcessingParameterNumber(
            self.ALTERNATIVES,
            self.tr("Alternative routes per pair (0 to 3)"),
            type=QgsProcessingParameterNumber.Integer,
            minValue=0,
            maxValue=3,
            defaultValue=0,
        )
        self.addParameter(alternatives)
        self.add_overlay_parameters()
        self.add_routing_options()
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.OUTPUT, self.tr("Shortest paths"), QgsProcessing.TypeVectorLine)
        )

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        start_source = self.parameterAsSource(parameters, self.START, context)
        end_source = self.parameterAsSource(parameters, self.END, context)
        start_id = self.parameterAsString(parameters, self.START_ID, context) or None
        end_id = self.parameterAsString(parameters, self.END_ID, context) or None
        starts = geo.read_points(start_source, context, start_id, feedback)
        ends = geo.read_points(end_source, context, end_id, feedback)
        mode = self.parameterAsEnum(parameters, self.MODE, context)
        alternatives = self.parameterAsInt(parameters, self.ALTERNATIVES, context)
        base = self.base_request(parameters, context, feedback)
        if mode == 0:
            if len(starts) != len(ends):
                feedback.pushWarning(
                    self.tr("{} starts and {} ends: only the first {} pairs are routed.").format(
                        len(starts), len(ends), min(len(starts), len(ends))
                    )
                )
            pairs = list(zip(starts, ends))
        else:
            pairs = [(s, e) for s in starts for e in ends]
            if len(pairs) > 5000:
                feedback.pushWarning(
                    self.tr(
                        "{} routes to compute. For travel times alone, the OD matrix is much faster."
                    ).format(len(pairs))
                )
        fields = fields_of(
            id_field_like(start_source, start_id, "sourceId"),
            id_field_like(end_source, end_id, "targetId"),
            int_field("alternative"),
            string_field("status"),
            double_field("distanceM"),
            double_field("durationS"),
            double_field("minutes"),
            double_field("cost"),
        )
        sink, dest = self.sink(parameters, self.OUTPUT, context, fields, QgsWkbTypes.LineString)
        for number, ((sid, spoint, _), (tid, tpoint, _)) in enumerate(pairs):
            if feedback.isCanceled():
                break
            result, error = self.try_call(
                feedback, package.route, route_request(base, [spoint, tpoint], alternatives)
            )
            if error is not None:
                feature = QgsFeature(fields)
                feature["sourceId"] = sid
                feature["targetId"] = tid
                feature["alternative"] = 0
                feature["status"] = error.code
                self.add_feature(sink, feature)
            else:
                for index, variant in enumerate(route_variants(result)):
                    feature = QgsFeature(fields)
                    feature["sourceId"] = sid
                    feature["targetId"] = tid
                    feature["alternative"] = index
                    feature["status"] = "ok"
                    feature["distanceM"] = round(variant["distanceM"], 1)
                    feature["durationS"] = round(variant["durationS"], 1)
                    feature["minutes"] = minutes(variant["durationS"])
                    feature["cost"] = round(variant["cost"], 2)
                    line = geo.line_geometry(variant.get("geometry") or [])
                    if line is not None:
                        feature.setGeometry(line)
                    self.add_feature(sink, feature)
            feedback.setProgress(100.0 * (number + 1) / max(1, len(pairs)))
        return {self.OUTPUT: dest}
