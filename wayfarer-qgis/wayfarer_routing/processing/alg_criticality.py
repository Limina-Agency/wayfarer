"""Critical roads: which bridge, tunnel or road, if it failed, would hurt most."""

from qgis.core import (
    QgsFeature,
    QgsGeometry,
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingParameterEnum,
    QgsProcessingParameterExtent,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterField,
    QgsProcessingParameterNumber,
    QgsWkbTypes,
)

from .. import geo
from .alg_analysis import MAX_MATRIX_CELLS
from .base import (
    WayfarerAlgorithm,
    double_field,
    fields_of,
    int_field,
    long_field,
    minutes,
    string_field,
)

MAX_CANDIDATES = 10000
DEFAULT_MAX_CANDIDATES = 1000
AUTO_KINDS = ("bridge", "tunnel", "ford")
RANKS = ("cut_off", "total_extra_time", "worst_extra_time")
# Degrees added around the trips when no extent is given: about 2 km.
TRIP_MARGIN_DEG = 0.02


class CriticalRoads(WayfarerAlgorithm):
    NAME = "critical_roads"
    DISPLAY = "Critical roads (which closure hurts most)"
    GROUP = "scenario"
    HELP = (
        "Closes candidate roads one at a time and ranks them by what each "
        "closure costs a set of trips: every bridge, tunnel or ford in an "
        "extent, the features of a layer (a line or polygon each: a bridge, "
        "a road section, a slope that may slide), or both.\n\n"
        "Trips are each place's trip to its nearest facility (villages to "
        "hospitals), or every origin to every destination.\n\n"
        "Each ranked road comes with the trips it cuts off, the trips it "
        "changes, the extra minutes summed over the trips still possible and "
        "the worst of them, and, for places, how many change their nearest "
        "facility. Rank by trips cut off (then total extra time), by total "
        "extra time or by worst extra time.\n\n"
        "Standing conditions (a flood already in, roads already closed) apply "
        "to the baseline and to every candidate, so the scan answers which "
        "road matters most once they are in place.\n\n"
        "The scan only searches again the trips whose path crosses each "
        "candidate. A time limit (or Cancel) stops it with the candidates "
        "evaluated so far. Needs a library with the criticality scan "
        "(wayfarer_criticality)."
    )

    TRIPS = "TRIPS"
    FROM = "FROM"
    TO = "TO"
    DIRECTION = "DIRECTION"
    AUTO = "AUTO"
    EXTENT = "EXTENT"
    CANDIDATES = "CANDIDATES"
    CANDIDATE_ID = "CANDIDATE_ID"
    CANDIDATE_DISTANCE = "CANDIDATE_DISTANCE"
    RANK_BY = "RANK_BY"
    LIMIT = "LIMIT"
    MAX_CANDIDATES = "MAX_CANDIDATES"
    TIME_LIMIT = "TIME_LIMIT"
    THRESHOLD = "THRESHOLD"
    OUTPUT = "OUTPUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.TRIPS,
                self.tr("Trips"),
                options=[
                    self.tr("Each place to its nearest facility"),
                    self.tr("Every origin to every destination"),
                ],
                defaultValue=0,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.FROM, self.tr("Places (or origins)"), [QgsProcessing.TypeVectorPoint]
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.TO, self.tr("Facilities (or destinations)"), [QgsProcessing.TypeVectorPoint]
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.DIRECTION,
                self.tr("Travel direction, for places"),
                options=[self.tr("From the facility to the place"), self.tr("From the place to the facility")],
                defaultValue=0,
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterEnum(
                self.AUTO,
                self.tr("Candidates found in the network"),
                options=[self.tr("Bridges"), self.tr("Tunnels"), self.tr("Fords")],
                allowMultiple=True,
                defaultValue=[0],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterExtent(
                self.EXTENT,
                self.tr("Look for them within (default: around the trips)"),
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.CANDIDATES,
                self.tr("Candidate roads from a layer (lines, polygons or points)"),
                [QgsProcessing.TypeVectorAnyGeometry],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.CANDIDATE_ID,
                self.tr("Candidate id field"),
                parentLayerParameterName=self.CANDIDATES,
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.CANDIDATE_DISTANCE,
                self.tr("A candidate closes the roads within (m) of its line or point"),
                type=QgsProcessingParameterNumber.Integer,
                minValue=1,
                defaultValue=geo.DEFAULT_LINE_PROJECTION_M,
            )
        )
        self.add_overlay_parameters(
            label=self.tr("Standing conditions: closures or a hazard already in place (optional)")
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.RANK_BY,
                self.tr("Rank by"),
                options=[
                    self.tr("Trips cut off, then total extra time"),
                    self.tr("Total extra time"),
                    self.tr("Worst extra time"),
                ],
                defaultValue=0,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.LIMIT,
                self.tr("Keep the top (0: every candidate)"),
                type=QgsProcessingParameterNumber.Integer,
                minValue=0,
                defaultValue=20,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.MAX_CANDIDATES,
                self.tr("Refuse more candidates than"),
                type=QgsProcessingParameterNumber.Integer,
                minValue=1,
                maxValue=MAX_CANDIDATES,
                defaultValue=DEFAULT_MAX_CANDIDATES,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.TIME_LIMIT,
                self.tr("Stop after (minutes; 0: no limit)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.0,
                defaultValue=0.0,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.THRESHOLD,
                self.tr("Minutes of change below which a trip counts as unchanged"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.0,
                defaultValue=0.5,
            )
        )
        self.add_routing_options(traffic=False)
        self.addParameter(
            QgsProcessingParameterFeatureSink(
                self.OUTPUT, self.tr("Critical roads"), QgsProcessing.TypeVectorLine
            )
        )

    # -- candidates -------------------------------------------------------

    def _layer_candidates(self, parameters, context, feedback):
        source = self.parameterAsSource(parameters, self.CANDIDATES, context)
        if source is None:
            return []
        id_field = self.parameterAsString(parameters, self.CANDIDATE_ID, context) or None
        distance = self.parameterAsInt(parameters, self.CANDIDATE_DISTANCE, context)
        transform = geo.to_wgs84_transform(source.sourceCrs(), context)
        candidates = []
        for feature in source.getFeatures():
            if feedback.isCanceled():
                break
            if not feature.hasGeometry():
                continue
            name = str(geo.feature_id_value(feature, id_field))
            parts = geo.geometry_parts_wgs84(feature.geometry(), transform)
            for number, (kind, points, holes) in enumerate(parts, 1):
                if holes:
                    feedback.pushWarning(
                        self.tr("Candidate {}: holes are ignored; the polygon closes every road inside it.").format(name)
                    )
                candidates.append(
                    {
                        "geometryKind": kind,
                        "points": [geo.geo_point(p) for p in points],
                        "projectionDistanceM": distance,
                        "id": name if len(parts) == 1 else "{}/{}".format(name, number),
                    }
                )
        return candidates

    def _auto_box(self, parameters, context, trip_points):
        if parameters.get(self.EXTENT) not in (None, ""):
            extent = self.parameterAsExtent(parameters, self.EXTENT, context, geo.wgs84())
            if not extent.isNull() and not extent.isEmpty():
                return {
                    "minLat": round(extent.yMinimum(), 7),
                    "minLng": round(extent.xMinimum(), 7),
                    "maxLat": round(extent.yMaximum(), 7),
                    "maxLng": round(extent.xMaximum(), 7),
                }
        lats = [p["lat"] for p in trip_points]
        lngs = [p["lng"] for p in trip_points]
        return {
            "minLat": round(max(-90.0, min(lats) - TRIP_MARGIN_DEG), 7),
            "minLng": round(max(-180.0, min(lngs) - TRIP_MARGIN_DEG), 7),
            "maxLat": round(min(90.0, max(lats) + TRIP_MARGIN_DEG), 7),
            "maxLng": round(min(180.0, max(lngs) + TRIP_MARGIN_DEG), 7),
        }

    # -- the scan ---------------------------------------------------------

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        if not package.can_criticality:
            raise QgsProcessingException(
                self.tr(
                    "This Wayfarer library has no criticality scan (wayfarer_criticality). "
                    "Point the plugin settings at a newer library."
                )
            )
        places_mode = self.parameterAsEnum(parameters, self.TRIPS, context) == 0
        from_points = geo.read_points(self.parameterAsSource(parameters, self.FROM, context), context, None, feedback)
        to_points = geo.read_points(self.parameterAsSource(parameters, self.TO, context), context, None, feedback)
        if not from_points or not to_points:
            raise QgsProcessingException(self.tr("Both trip layers need at least one point."))
        if len(from_points) * len(to_points) > MAX_MATRIX_CELLS:
            raise QgsProcessingException(
                self.tr("{} by {} trips is more than one scan takes ({}); use fewer points.").format(
                    len(from_points), len(to_points), MAX_MATRIX_CELLS
                )
            )
        request = self.base_request(parameters, context, feedback)
        froms = [p for _, p, _ in from_points]
        tos = [p for _, p, _ in to_points]
        if places_mode:
            request["places"], request["facilities"] = froms, tos
            from_facility = self.parameterAsEnum(parameters, self.DIRECTION, context) == 0
            request["direction"] = "to_source" if from_facility else "from_source"
        else:
            request["origins"], request["destinations"] = froms, tos

        candidates = {}
        kinds = [AUTO_KINDS[i] for i in self.parameterAsEnums(parameters, self.AUTO, context)]
        if kinds:
            candidates["auto"] = {"bbox": self._auto_box(parameters, context, froms + tos), "kinds": kinds}
        geometries = self._layer_candidates(parameters, context, feedback)
        if geometries:
            candidates["geometries"] = geometries
        if not candidates:
            raise QgsProcessingException(
                self.tr("No candidates: pick bridges, tunnels or fords, or give a candidate layer.")
            )
        request["candidates"] = candidates
        request["rankBy"] = RANKS[self.parameterAsEnum(parameters, self.RANK_BY, context)]
        limit = self.parameterAsInt(parameters, self.LIMIT, context)
        if limit > 0:
            request["limit"] = limit
        request["maxCandidates"] = self.parameterAsInt(parameters, self.MAX_CANDIDATES, context)
        time_limit = self.parameterAsDouble(parameters, self.TIME_LIMIT, context)
        if time_limit > 0:
            request["timeBudgetMs"] = int(round(time_limit * 60000))
        request["minChangeS"] = self.parameterAsDouble(parameters, self.THRESHOLD, context) * 60.0
        request["includeGeometry"] = True

        feedback.setProgressText(self.tr("Closing each candidate in turn"))
        result = self.must_call(feedback, package.criticality, request)

        fields = fields_of(
            int_field("rank"),
            string_field("candidateId"),
            string_field("source"),
            string_field("name"),
            long_field("osmWayId"),
            int_field("cutOffTrips"),
            int_field("changedTrips"),
            int_field("affectedTrips"),
            double_field("totalExtraMinutes"),
            double_field("worstExtraMinutes"),
            double_field("totalExtraDistanceM"),
            int_field("facilityChanged"),
            int_field("edgeCount"),
        )
        sink, dest = self.sink(parameters, self.OUTPUT, context, fields, QgsWkbTypes.MultiLineString)
        for impact in result.get("candidates") or []:
            feature = QgsFeature(fields)
            feature["rank"] = impact.get("rank")
            feature["candidateId"] = impact.get("id")
            feature["source"] = impact.get("source")
            feature["name"] = impact.get("name")
            feature["osmWayId"] = impact.get("osmWayId")
            feature["cutOffTrips"] = impact.get("cutOffPairCount", 0)
            feature["changedTrips"] = impact.get("changedPairCount", 0)
            feature["affectedTrips"] = impact.get("affectedPairCount", 0)
            feature["totalExtraMinutes"] = minutes(impact.get("totalExtraS") or 0.0)
            feature["worstExtraMinutes"] = minutes(impact.get("worstExtraS") or 0.0)
            feature["totalExtraDistanceM"] = round(impact.get("totalExtraDistanceM") or 0.0, 1)
            feature["facilityChanged"] = impact.get("facilityChangedCount", 0)
            feature["edgeCount"] = len(impact.get("edgeIds") or [])
            lines = [[geo.qgs_point(p) for p in line] for line in impact.get("geometry") or [] if len(line) >= 2]
            if lines:
                feature.setGeometry(QgsGeometry.fromMultiPolylineXY(lines))
            self.add_feature(sink, feature)

        evaluated = result.get("evaluatedCandidateCount", 0)
        total = result.get("candidateCount", 0)
        feedback.pushInfo(
            self.tr("{} of {} candidates evaluated over {} trips ({} reachable); {} trips searched again.").format(
                evaluated,
                total,
                result.get("pairCount", 0),
                result.get("reachablePairCount", 0),
                result.get("recomputedCellCount", 0),
            )
        )
        if not result.get("complete", True):
            reasons = {
                "time_budget": self.tr("the time limit ran out"),
                "cancelled": self.tr("it was cancelled"),
                "deadline_exceeded": self.tr("its deadline passed"),
            }
            feedback.pushWarning(
                self.tr("The scan stopped early because {}: the ranking covers the evaluated candidates only.").format(
                    reasons.get(result.get("stopped"), str(result.get("stopped")))
                )
            )
        if total == 0:
            feedback.pushWarning(self.tr("No candidate found: widen the extent or pick other kinds."))
        return {self.OUTPUT: dest}
