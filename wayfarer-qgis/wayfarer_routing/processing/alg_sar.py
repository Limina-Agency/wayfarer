"""Search and rescue: where a missing person could be by now."""

from qgis.core import (
    QgsFeature,
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingParameterDefinition,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterField,
    QgsProcessingParameterNumber,
    QgsProcessingParameterPoint,
    QgsWkbTypes,
)

from .. import engine, geo
from .alg_routes import route_request
from .base import WayfarerAlgorithm, double_field, fields_of, int_field, string_field

ZONE_KINDS = ("no_go", "avoid", "weight")


class SarReach(WayfarerAlgorithm):
    NAME = "sar_reach"
    DISPLAY = "Missing person reach"
    GROUP = "sar"
    HELP = (
        "Predicts where a missing person could be by now, from the last known "
        "position and the time since they were last seen: what a fast, a "
        "typical and a slow person could have reached along paths and roads "
        "(walking pace from the built-in model, or a team's calibrated one), "
        "and the likely routes outwards, with the share of people who could "
        "have got that far.\n\n"
        "Zones (polygons) shape the prediction: a 'kind' field of no_go (a "
        "river, a cliff band), avoid (dense forest, private ground) or weight "
        "(with a 'factor' field, places people are drawn to). Destinations "
        "(points: a car park, a hut, a village) each get a likely route.\n\n"
        "This is a planning aid, not a replacement for a search manager's "
        "judgement."
    )

    LKP = "LKP"
    ELAPSED_H = "ELAPSED_H"
    UNCERTAINTY = "UNCERTAINTY"
    SPEED_FACTOR = "SPEED_FACTOR"
    MOVING = "MOVING"
    SECTORS = "SECTORS"
    ZONES = "ZONES"
    DESTINATIONS = "DESTINATIONS"
    DESTINATION_ID = "DESTINATION_ID"
    AREAS = "AREAS"
    ROUTES = "ROUTES"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(QgsProcessingParameterPoint(self.LKP, self.tr("Last known position")))
        self.addParameter(
            QgsProcessingParameterNumber(
                self.ELAPSED_H,
                self.tr("Hours since last seen"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.05,
                maxValue=240.0,
                defaultValue=3.0,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.UNCERTAINTY,
                self.tr("Uncertainty of the last known position (m)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.0,
                maxValue=5000.0,
                defaultValue=0.0,
            )
        )
        self.add_profile_parameter(default="on_foot", label=self.tr("How the person travels"))
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.ZONES,
                self.tr("Zones (polygons with a 'kind' field: no_go, avoid, weight)"),
                [QgsProcessing.TypeVectorPolygon],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.DESTINATIONS,
                self.tr("Possible destinations (points)"),
                [QgsProcessing.TypeVectorPoint],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.DESTINATION_ID,
                self.tr("Destination name field"),
                parentLayerParameterName=self.DESTINATIONS,
                optional=True,
            )
        )
        advanced = [
            QgsProcessingParameterNumber(
                self.SPEED_FACTOR,
                self.tr("Speed under the conditions (1 normal, 0.9 night or snow)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.05,
                maxValue=2.0,
                defaultValue=1.0,
            ),
            QgsProcessingParameterNumber(
                self.MOVING,
                self.tr("Most of the time spent moving (0 to 1)"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.01,
                maxValue=1.0,
                defaultValue=1.0,
            ),
            QgsProcessingParameterNumber(
                self.SECTORS,
                self.tr("Likely routes outwards: bearing sectors (0 to 64)"),
                type=QgsProcessingParameterNumber.Integer,
                minValue=0,
                maxValue=64,
                defaultValue=24,
            ),
        ]
        for param in advanced:
            param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
            self.addParameter(param)
        self.add_overlay_parameters(self.tr("Closures (polygons, lines or points)"))
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.AREAS, self.tr("Reach areas"), QgsProcessing.TypeVectorPolygon)
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink(self.ROUTES, self.tr("Likely routes"), QgsProcessing.TypeVectorLine)
        )

    def _zones(self, parameters, context, feedback):
        source = self.parameterAsSource(parameters, self.ZONES, context)
        if source is None:
            return []
        transform = geo.to_wgs84_transform(source.sourceCrs(), context)
        zones = []
        for feature in source.getFeatures():
            fields = feature.fields()
            kind = feature["kind"] if fields.lookupField("kind") >= 0 else "avoid"
            kind = str(kind or "avoid").strip().lower()
            if kind not in ZONE_KINDS:
                raise QgsProcessingException(
                    self.tr("Zone {} has kind '{}'; use no_go, avoid or weight.").format(feature.id(), kind)
                )
            label = feature["id"] if fields.lookupField("id") >= 0 else None
            for number, (part_kind, ring, _) in enumerate(geo.geometry_parts_wgs84(feature.geometry(), transform)):
                if part_kind != "polygon":
                    continue
                ring = ring[:-1] if ring[0] == ring[-1] else ring
                zone = {
                    "id": "{}{}".format(label if label not in (None, "") else feature.id(), "" if number == 0 else "-%d" % number),
                    "kind": kind,
                    "polygon": [geo.geo_point(p) for p in ring],
                }
                if kind == "weight":
                    factor = feature["factor"] if fields.lookupField("factor") >= 0 else None
                    if factor in (None, ""):
                        raise QgsProcessingException(self.tr("Weight zone {} needs a 'factor'.").format(feature.id()))
                    zone["factor"] = float(factor)
                zones.append(zone)
        return zones

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        if not engine.library().has_sar:
            raise QgsProcessingException(
                self.tr("The Wayfarer library in use was built without search-and-rescue planning.")
            )
        point = self.parameterAsPoint(parameters, self.LKP, context, geo.wgs84())
        lkp = geo.geo_point(point)
        profile = self.profile(parameters, context)
        request = {
            "lastKnown": lkp,
            "elapsedS": self.parameterAsDouble(parameters, self.ELAPSED_H, context) * 3600.0,
            "profile": profile,
            "polygons": {},
            "includeEdgeIds": False,
            "maxEdges": 1,
            "routeSectors": self.parameterAsInt(parameters, self.SECTORS, context),
        }
        uncertainty = self.parameterAsDouble(parameters, self.UNCERTAINTY, context)
        if uncertainty:
            request["uncertaintyM"] = uncertainty
        speed = self.parameterAsDouble(parameters, self.SPEED_FACTOR, context)
        if speed != 1.0:
            request["speedFactor"] = speed
        moving = self.parameterAsDouble(parameters, self.MOVING, context)
        if moving != 1.0:
            request["movingFraction"] = moving
        zones = self._zones(parameters, context, feedback)
        if zones:
            request["zones"] = zones
        destinations_src = self.parameterAsSource(parameters, self.DESTINATIONS, context)
        if destinations_src is not None:
            dest_field = self.parameterAsString(parameters, self.DESTINATION_ID, context) or None
            request["destinations"] = [
                {"id": str(pid), "point": p}
                for pid, p, _ in geo.read_points(destinations_src, context, dest_field, feedback)
            ]
        overlays = self.overlays(parameters, context, feedback)
        if overlays:
            request["overlays"] = overlays
        feedback.setProgressText(self.tr("Predicting reach"))
        result = self.must_call(feedback, package.sar_reach, request)
        # Notes on the answer are `notes`; a library from before the 1.0
        # envelope had them as text under `warnings`, which now holds the
        # request's warnings as objects.
        for note in result.get("notes") or []:
            feedback.pushWarning(note)
        for warning in result.get("warnings") or []:
            feedback.pushWarning(warning if isinstance(warning, str) else warning.get("message", str(warning)))

        area_fields = fields_of(
            string_field("person"),
            double_field("hours"),
            double_field("contourS"),
            int_field("edgeCount"),
            double_field("networkKm"),
            double_field("maxRadiusM"),
        )
        areas, areas_dest = self.sink(parameters, self.AREAS, context, area_fields, QgsWkbTypes.MultiPolygon)
        # Slow first, so the smaller areas draw on top of the larger.
        for area in sorted(result.get("areas") or [], key=lambda a: -(a.get("contourS") or 0)):
            feature = QgsFeature(area_fields)
            feature["person"] = area.get("person")
            feature["contourS"] = round(area.get("contourS") or 0.0, 1)
            feature["hours"] = round((area.get("contourS") or 0.0) / 3600.0, 2)
            feature["edgeCount"] = area.get("edgeCount")
            feature["networkKm"] = round((area.get("networkLengthM") or 0.0) / 1000.0, 2)
            feature["maxRadiusM"] = round(area.get("maxRadiusM") or 0.0, 1)
            geometry = geo.multipolygon_geometry(area.get("polygon"))
            if geometry is not None:
                feature.setGeometry(geometry)
            self.add_feature(areas, feature)

        route_fields = fields_of(
            string_field("kind"),
            string_field("target"),
            double_field("bearingDeg"),
            int_field("reachable"),
            double_field("reachProbability"),
            double_field("distanceM"),
            double_field("durationS"),
            double_field("fastH"),
            double_field("typicalH"),
            double_field("slowH"),
        )
        routes, routes_dest = self.sink(parameters, self.ROUTES, context, route_fields, QgsWkbTypes.LineString)
        likely = result.get("routes") or []
        base = {"profile": profile}
        if overlays:
            base["overlays"] = overlays
        for number, route in enumerate(likely):
            if feedback.isCanceled():
                break
            target = route.get("target") or {}
            feature = QgsFeature(route_fields)
            feature["kind"] = target.get("kind")
            feature["target"] = str(target.get("id") if target.get("kind") == "destination" else target.get("sector"))
            feature["bearingDeg"] = target.get("bearing_deg")
            feature["reachable"] = 1 if route.get("reachable") else 0
            feature["reachProbability"] = round(route.get("reachProbability") or 0.0, 4)
            if route.get("distanceM") is not None:
                feature["distanceM"] = round(route["distanceM"], 1)
            if route.get("durationS") is not None:
                feature["durationS"] = round(route["durationS"], 1)
            arrivals = route.get("arrivalElapsedS") or {}
            for key, name in (("fast", "fastH"), ("typical", "typicalH"), ("slow", "slowH")):
                if arrivals.get(key) is not None:
                    feature[name] = round(arrivals[key] / 3600.0, 2)
            # The C library reports a likely route as edge ids; its line is
            # the same profile's route from the last known position.
            if target.get("point") and route.get("reachable"):
                path, _ = self.try_call(feedback, package.route, route_request(base, [lkp, target["point"]]))
                if path is not None:
                    line = geo.line_geometry(path.get("geometry") or [])
                    if line is not None:
                        feature.setGeometry(line)
            if not feature.hasGeometry() and target.get("point"):
                feature.setGeometry(geo.straight_line(lkp, target["point"]))
            self.add_feature(routes, feature)
            feedback.setProgress(100.0 * (number + 1) / max(1, len(likely)))
        return {self.AREAS: areas_dest, self.ROUTES: routes_dest}
