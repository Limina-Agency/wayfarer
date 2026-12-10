"""Hazard scenarios: what a flood, fire or landslide does to access."""

from qgis.core import (
    QgsFeature,
    QgsGeometry,
    QgsProcessing,
    QgsProcessingException,
    QgsProcessingParameterEnum,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterField,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
    QgsWkbTypes,
)

from .. import geo
from .alg_analysis import (
    MAX_ISOCHRONE_ORIGINS,
    MAX_MATRIX_CELLS,
    add_polygon_parameters,
    polygon_options,
)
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


class HazardImpact(WayfarerAlgorithm):
    NAME = "hazard_impact"
    DISPLAY = "Hazard impact on access"
    GROUP = "scenario"
    HELP = (
        "Runs the same analysis with and without a hazard layer (a flood "
        "extent, fire perimeter, landslide, collapsed bridges) and reports what "
        "changed. The hazard closes the roads it covers for this run only, "
        "with no recompile.\n\n"
        "Places (villages, care homes, addresses): the nearest facility (by "
        "route cost) and travel time before and after, the extra minutes, "
        "whether the nearest facility changed, and a status: unchanged, "
        "slower, faster, cut_off (reachable before, not after), reconnected "
        "(the reverse, when the layer opens roads) or unreachable (in neither "
        "run). Places inside the hazard itself are reported as cut_off only "
        "when their roads are closed.\n\n"
        "Coverage: with contours given, the area within reach of any facility "
        "before and after, the area lost and any area gained.\n\n"
        "The hazard layer's features can carry a 'policy' field (no_go, "
        "slow_go, warning) to grade them; without one they close the roads."
    )

    FACILITIES = "FACILITIES"
    FACILITY_ID = "FACILITY_ID"
    PLACES = "PLACES"
    PLACE_ID = "PLACE_ID"
    DIRECTION = "DIRECTION"
    THRESHOLD = "THRESHOLD"
    CONTOURS = "CONTOURS"
    PLACES_OUT = "PLACES_OUT"
    COVERAGE_OUT = "COVERAGE_OUT"

    def initAlgorithm(self, config=None):
        self.add_package_parameter()
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.OVERLAYS,
                self.tr("Hazard (polygons, lines or points)"),
                [QgsProcessing.TypeVectorAnyGeometry],
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.OVERLAY_POLICY,
                self.tr("Hazard policy, when a feature has no 'policy' field"),
                options=[self.tr("Closed (no go)"), self.tr("Slow going (cost x2)"), self.tr("Warning only")],
                defaultValue=0,
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.FACILITIES,
                self.tr("Facilities (hospitals, fire stations, shelters)"),
                [QgsProcessing.TypeVectorPoint],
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
            QgsProcessingParameterFeatureSource(
                self.PLACES,
                self.tr("Places to check (villages, care homes)"),
                [QgsProcessing.TypeVectorPoint],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterField(
                self.PLACE_ID, self.tr("Place id field"), parentLayerParameterName=self.PLACES, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.DIRECTION,
                self.tr("Travel direction"),
                options=[self.tr("From the facility to the place"), self.tr("From the place to the facility")],
                defaultValue=0,
            )
        )
        self.add_profile_parameter()
        self.addParameter(
            QgsProcessingParameterNumber(
                self.THRESHOLD,
                self.tr("Minutes of change below which a place counts as unchanged"),
                type=QgsProcessingParameterNumber.Double,
                minValue=0.0,
                defaultValue=0.5,
            )
        )
        self.addParameter(
            QgsProcessingParameterString(
                self.CONTOURS,
                self.tr("Coverage contours in minutes (empty: no coverage polygons)"),
                defaultValue="10,20",
                optional=True,
            )
        )
        self.add_routing_options()
        add_polygon_parameters(self)
        self.addParameter(
            QgsProcessingParameterFeatureSink(
                self.PLACES_OUT, self.tr("Access before and after"), QgsProcessing.TypeVectorPoint, optional=True
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink(
                self.COVERAGE_OUT, self.tr("Coverage before and after"), QgsProcessing.TypeVectorPolygon, optional=True
            )
        )

    # -- access to the nearest facility -----------------------------------
    #
    # Both paths give, per place, (before, after, status) where before and
    # after are (facility index, durationS, distanceM) of the nearest
    # facility by route cost, or None.

    def _places_scenario(self, feedback, package, base, hazard, facilities, places, from_facility, threshold_s):
        """The library's scenario call: one nearest-facility comparison per
        chunk of places (a chunk's places by facilities stay within the
        matrix limit)."""
        rows = []
        facility_points = [p for _, p, _ in facilities]
        per_request = max(1, MAX_MATRIX_CELLS // max(1, len(facilities)))
        edge_count = 0
        for _, chunk in geo.chunks(places, per_request):
            nearest = dict(base)
            nearest.pop("overlays", None)
            nearest["places"] = [p for _, p, _ in chunk]
            nearest["facilities"] = facility_points
            nearest["k"] = 1
            nearest["direction"] = "to_source" if from_facility else "from_source"
            request = {"base": {"nearest": nearest}, "overlays": hazard, "minChangeS": threshold_s}
            result = self.must_call(feedback, package.scenario, request)
            edge_count = max(edge_count, result.get("overlayEdgeCount") or 0)
            by_index = {place["placeIndex"]: place for place in result["nearest"]["places"]}
            for index in range(len(chunk)):
                place = by_index.get(index) or {}
                rows.append(
                    (
                        _first_facility(place.get("before")),
                        _first_facility(place.get("after")),
                        place.get("status", "unreachable"),
                    )
                )
        if edge_count == 0:
            feedback.pushWarning(self.tr("The hazard covers no road of the network: check its extent and CRS."))
        return rows

    def _places_matrix(self, feedback, package, before_base, after_base, facilities, places, from_facility, threshold_s):
        """Without the scenario call: two matrices, compared here."""
        before = self._nearest_by_cost(feedback, package, before_base, facilities, places, from_facility)
        feedback.setProgress(25)
        feedback.setProgressText(self.tr("Access with the hazard"))
        after = self._nearest_by_cost(feedback, package, after_base, facilities, places, from_facility)
        rows = []
        for b, a in zip(before, after):
            if b is None:
                status = "reconnected" if a is not None else "unreachable"
            elif a is None:
                status = "cut_off"
            else:
                delta = a[1] - b[1]
                if delta >= threshold_s and delta > 0:
                    status = "slower"
                elif -delta >= threshold_s and delta < 0:
                    status = "faster"
                else:
                    status = "unchanged"
            rows.append((b, a, status))
        return rows

    def _nearest_by_cost(self, feedback, package, base, facilities, places, from_facility):
        """For each place, (facility index, durationS, distanceM) of the
        cheapest reachable facility, or None."""
        best = [None] * len(places)
        cost = [None] * len(places)
        per_request = max(1, MAX_MATRIX_CELLS // max(1, len(facilities)))
        facility_points = [p for _, p, _ in facilities]
        for offset, chunk in geo.chunks(places, per_request):
            chunk_points = [p for _, p, _ in chunk]
            request = dict(base, includeEdgeIds=False)
            if from_facility:
                request["sources"], request["targets"] = facility_points, chunk_points
            else:
                request["sources"], request["targets"] = chunk_points, facility_points
            result = self.must_call(feedback, package.matrix, request)
            for cell in result["cells"]:
                if cell["status"] != "reachable":
                    continue
                if from_facility:
                    place, facility = offset + cell["targetIndex"], cell["sourceIndex"]
                else:
                    place, facility = offset + cell["sourceIndex"], cell["targetIndex"]
                key = (cell.get("cost", cell["durationS"]), facility)
                if cost[place] is None or key < cost[place]:
                    cost[place] = key
                    best[place] = (facility, cell["durationS"], cell["distanceM"])
        return best

    # -- coverage ---------------------------------------------------------
    #
    # Both paths give {contour seconds: {"before"|"after"|"lost"|"gained":
    # QgsGeometry}}.

    def _isochrone_request(self, base, group, contours_s, direction):
        request = dict(base)
        request["origin"] = group[0][1]
        if len(group) > 1:
            request["origins"] = [{"point": p} for _, p, _ in group[1:]]
        request["contours"] = [{"contour": c, "metric": "time_seconds"} for c in contours_s]
        request["order"] = "time"
        request["direction"] = direction
        request["includeEdgeIds"] = False
        return request

    def _coverage_scenario(self, feedback, package, base, hazard, facilities, contours_s, direction):
        """The library's scenario call: both runs and their difference drawn
        on one grid, for up to 64 facilities."""
        isochrone = self._isochrone_request(base, facilities, contours_s, direction)
        isochrone.pop("overlays", None)
        request = {"base": {"isochrone": isochrone}, "overlays": hazard}
        result = self.must_call(feedback, package.scenario, request)
        if not result.get("overlayEdgeCount"):
            feedback.pushWarning(self.tr("The hazard covers no road of the network: check its extent and CRS."))
        comparison = result["isochrone"]
        cover = {}
        for scenario in ("before", "after"):
            for bucket in (comparison.get(scenario) or {}).get("buckets") or []:
                geometry = geo.multipolygon_geometry(bucket.get("polygon"))
                if geometry is not None:
                    cover.setdefault(float(bucket["contour"]), {})[scenario] = geometry
        for contour in comparison.get("contours") or []:
            for scenario, key in (("lost", "lostPolygon"), ("gained", "gainedPolygon")):
                geometry = geo.multipolygon_geometry(contour.get(key))
                if geometry is not None:
                    cover.setdefault(float(contour["contour"]), {})[scenario] = geometry
        return cover

    def _coverage_union(self, feedback, package, before_base, after_base, facilities, contours_s, direction, gains):
        """Without the scenario call (or past 64 facilities): each run's
        areas, unioned over groups of 64 facilities, compared here."""
        runs = {}
        for scenario, base in (("before", before_base), ("after", after_base)):
            feedback.setProgressText(
                self.tr("Coverage before the hazard") if scenario == "before" else self.tr("Coverage with the hazard")
            )
            merged = {}
            for _, group in geo.chunks(facilities, MAX_ISOCHRONE_ORIGINS):
                request = self._isochrone_request(base, group, contours_s, direction)
                result = self.must_call(feedback, package.isochrone, request)
                for bucket in result.get("buckets") or []:
                    geometry = geo.multipolygon_geometry(bucket.get("polygon"))
                    if geometry is not None:
                        merged.setdefault(float(bucket["contour"]), []).append(geometry)
            runs[scenario] = {
                contour: (parts[0] if len(parts) == 1 else QgsGeometry.unaryUnion(parts))
                for contour, parts in merged.items()
            }
        cover = {}
        for contour in set(runs["before"]) | set(runs["after"]):
            b = runs["before"].get(contour)
            a = runs["after"].get(contour)
            entry = cover.setdefault(contour, {})
            if b is not None:
                entry["before"] = b
                entry["lost"] = b.difference(a) if a is not None else QgsGeometry(b)
            if a is not None:
                entry["after"] = a
                # Closures and slow going only take area away: a "gained"
                # part would be the two runs' polygons not lining up.
                if gains:
                    entry["gained"] = a.difference(b) if b is not None else QgsGeometry(a)
        return cover

    def processAlgorithm(self, parameters, context, feedback):
        package = self.package(parameters, context)
        hazard = self.overlays(parameters, context, feedback)
        if not hazard:
            raise QgsProcessingException(self.tr("The hazard layer has no usable features."))
        fac_src = self.parameterAsSource(parameters, self.FACILITIES, context)
        fac_id = self.parameterAsString(parameters, self.FACILITY_ID, context) or None
        facilities = geo.read_points(fac_src, context, fac_id, feedback)
        if not facilities:
            raise QgsProcessingException(self.tr("The facility layer is empty."))
        places_src = self.parameterAsSource(parameters, self.PLACES, context)
        place_id = self.parameterAsString(parameters, self.PLACE_ID, context) or None
        from_facility = self.parameterAsEnum(parameters, self.DIRECTION, context) == 0
        threshold_s = self.parameterAsDouble(parameters, self.THRESHOLD, context) * 60.0
        contour_text = (self.parameterAsString(parameters, self.CONTOURS, context) or "").strip()
        before_base = self.base_request(parameters, context, feedback, overlays=[])
        after_base = dict(before_base)
        after_base["overlays"] = hazard
        results = {}

        if places_src is not None and self.PLACES_OUT in parameters and parameters[self.PLACES_OUT] is not None:
            places = geo.read_points(places_src, context, place_id, feedback)
            feedback.setProgressText(self.tr("Access before and with the hazard"))
            # The engine's nearest scenario takes no traffic speeds; the
            # two matrix runs below do.
            if package.can_scenario and "trafficSpeeds" not in before_base:
                rows = self._places_scenario(
                    feedback, package, before_base, hazard, facilities, places, from_facility, threshold_s
                )
            else:
                feedback.setProgressText(self.tr("Access before the hazard"))
                rows = self._places_matrix(
                    feedback, package, before_base, after_base, facilities, places, from_facility, threshold_s
                )
            feedback.setProgress(50)
            fields = fields_of(
                id_field_like(places_src, place_id, "placeId"),
                id_field_like(fac_src, fac_id, "beforeFacilityId"),
                double_field("beforeMinutes"),
                double_field("beforeDistanceM"),
                id_field_like(fac_src, fac_id, "afterFacilityId"),
                double_field("afterMinutes"),
                double_field("afterDistanceM"),
                double_field("extraMinutes"),
                int_field("facilityChanged"),
                string_field("status"),
            )
            sink, places_dest = self.sink(parameters, self.PLACES_OUT, context, fields, QgsWkbTypes.Point)
            counts = {}
            for (pid, point, _), (b, a, status) in zip(places, rows):
                feature = QgsFeature(fields)
                feature["placeId"] = pid
                if b is not None:
                    feature["beforeFacilityId"] = facilities[b[0]][0]
                    feature["beforeMinutes"] = minutes(b[1])
                    feature["beforeDistanceM"] = round(b[2], 1)
                if a is not None:
                    feature["afterFacilityId"] = facilities[a[0]][0]
                    feature["afterMinutes"] = minutes(a[1])
                    feature["afterDistanceM"] = round(a[2], 1)
                if a is not None and b is not None:
                    feature["extraMinutes"] = minutes(a[1] - b[1])
                if a is not None or b is not None:
                    feature["facilityChanged"] = int(a is None or b is None or a[0] != b[0])
                feature["status"] = status
                counts[status] = counts.get(status, 0) + 1
                feature.setGeometry(QgsGeometry.fromPointXY(geo.qgs_point(point)))
                self.add_feature(sink, feature)
            results[self.PLACES_OUT] = places_dest
            feedback.pushInfo(
                self.tr("Places: ")
                + ", ".join("{} {}".format(counts[k], k) for k in sorted(counts))
            )

        if contour_text and self.COVERAGE_OUT in parameters and parameters[self.COVERAGE_OUT] is not None:
            contours_min = parse_number_list(contour_text, self.tr("Contour"))
            contours_s = [round(c * 60.0, 3) for c in contours_min]
            direction = "reverse" if not from_facility else "forward"
            polygons = polygon_options(self, parameters, context)
            iso_before = dict(before_base, polygons=polygons)
            iso_after = dict(after_base, polygons=polygons)
            if package.can_scenario and len(facilities) <= MAX_ISOCHRONE_ORIGINS:
                feedback.setProgressText(self.tr("Coverage before and with the hazard"))
                cover = self._coverage_scenario(feedback, package, iso_before, hazard, facilities, contours_s, direction)
            else:
                gains = any(item.get("policy") in ("open", "discount") for item in hazard)
                cover = self._coverage_union(
                    feedback, package, iso_before, iso_after, facilities, contours_s, direction, gains
                )
            feedback.setProgress(90)
            fields = fields_of(
                string_field("scenario"),
                double_field("minutes"),
                double_field("areaKm2"),
            )
            sink, cover_dest = self.sink(parameters, self.COVERAGE_OUT, context, fields, QgsWkbTypes.MultiPolygon)
            from qgis.core import QgsDistanceArea

            area_calc = QgsDistanceArea()
            area_calc.setSourceCrs(geo.wgs84(), context.transformContext())
            area_calc.setEllipsoid("WGS84")
            for contour in sorted(cover, reverse=True):
                for scenario in ("before", "after", "lost", "gained"):
                    geometry = cover[contour].get(scenario)
                    if geometry is None or geometry.isEmpty():
                        continue
                    feature = QgsFeature(fields)
                    feature["scenario"] = scenario
                    feature["minutes"] = minutes(contour)
                    feature["areaKm2"] = round(area_calc.measureArea(geometry) / 1e6, 3)
                    if not geometry.isMultipart():
                        geometry.convertToMultiType()
                    feature.setGeometry(geometry)
                    self.add_feature(sink, feature)
            results[self.COVERAGE_OUT] = cover_dest
        feedback.setProgress(100)
        if not results:
            feedback.pushWarning(
                self.tr("Nothing to do: give places to check, coverage contours, or both.")
            )
        return results


def _first_facility(facilities):
    """(facility index, durationS, distanceM) of a scenario place's nearest
    facility, or None."""
    if not facilities:
        return None
    first = facilities[0]
    return (first["facilityIndex"], first["durationS"], first["distanceM"])
