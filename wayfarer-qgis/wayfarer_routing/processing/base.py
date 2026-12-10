"""What every Wayfarer algorithm shares: the package, the profile, overlays
from a layer, routing options, and running a request so that Processing's
Cancel button stops it."""

import datetime
import json

from qgis.core import (
    QgsFeatureSink,
    QgsField,
    QgsFields,
    QgsProcessing,
    QgsProcessingAlgorithm,
    QgsProcessingException,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterDefinition,
    QgsProcessingParameterEnum,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterFile,
    QgsProcessingParameterNumber,
    QgsProcessingParameterString,
)
from qgis.PyQt.QtCore import QCoreApplication, QVariant

from .. import engine, geo, native, traffic

GROUPS = {
    "package": "Routing packages",
    "routing": "Routing",
    "analysis": "Network analysis",
    "scenario": "Hazard scenarios",
    "tracks": "GPS tracks",
    "network": "Network data",
    "sar": "Search and rescue",
}


def tr(text):
    return QCoreApplication.translate("Wayfarer", text)


def double_field(name):
    return QgsField(name, QVariant.Double)


def int_field(name):
    return QgsField(name, QVariant.Int)


def string_field(name):
    return QgsField(name, QVariant.String)


def long_field(name):
    return QgsField(name, QVariant.LongLong)


def copy_field(original, name=None):
    copy = QgsField(original)
    if name:
        copy.setName(name)
    return copy


def id_field_like(source, id_field, name):
    """A field for ids: the id field's type, or an integer for feature ids."""
    if source is not None and id_field:
        index = source.fields().lookupField(id_field)
        if index >= 0:
            original = source.fields().at(index)
            copy = QgsField(original)
            copy.setName(name)
            return copy
    return QgsField(name, QVariant.LongLong)


def fields_of(*items):
    fields = QgsFields()
    for item in items:
        fields.append(item)
    return fields


HAZMAT_CLASSES = [
    ("general", "Any dangerous goods"),
    ("explosive", "Explosives"),
    ("flammable", "Flammable"),
    ("gas", "Gas"),
    ("water", "Harmful to water"),
]
BICYCLE_TYPES = [("road", "Road"), ("hybrid", "Hybrid"), ("city", "City"), ("mountain", "Mountain")]


def minutes(seconds):
    return None if seconds is None else round(float(seconds) / 60.0, 3)


class WayfarerAlgorithm(QgsProcessingAlgorithm):
    """Base class. Subclasses set NAME, DISPLAY, GROUP and HELP."""

    NAME = ""
    DISPLAY = ""
    GROUP = "routing"
    HELP = ""

    PACKAGE = "PACKAGE"
    PROFILE = "PROFILE"
    OVERLAYS = "OVERLAYS"
    OVERLAY_POLICY = "OVERLAY_POLICY"
    AVOID_MOTORWAYS = "AVOID_MOTORWAYS"
    AVOID_TOLLS = "AVOID_TOLLS"
    AVOID_FERRIES = "AVOID_FERRIES"
    DEPARTURE = "DEPARTURE"
    SNAP_RADIUS = "SNAP_RADIUS"
    OPTIONS_JSON = "OPTIONS_JSON"
    TRAFFIC_LAYER = "TRAFFIC_LAYER"
    TRAFFIC_FILE = "TRAFFIC_FILE"
    TOP_SPEED = "TOP_SPEED"
    TRUCK_HEIGHT = "TRUCK_HEIGHT"
    TRUCK_WIDTH = "TRUCK_WIDTH"
    TRUCK_LENGTH = "TRUCK_LENGTH"
    TRUCK_WEIGHT = "TRUCK_WEIGHT"
    TRUCK_AXLE_LOAD = "TRUCK_AXLE_LOAD"
    TRUCK_HAZMAT = "TRUCK_HAZMAT"
    TRUCK_TUNNEL = "TRUCK_TUNNEL"
    BICYCLE_TYPE = "BICYCLE_TYPE"
    BICYCLE_SPEED = "BICYCLE_SPEED"
    BICYCLE_USE_ROADS = "BICYCLE_USE_ROADS"

    def tr(self, text):
        return tr(text)

    def createInstance(self):
        return type(self)()

    def name(self):
        return self.NAME

    def displayName(self):
        return self.tr(self.DISPLAY)

    def group(self):
        return self.tr(GROUPS[self.GROUP])

    def groupId(self):
        return self.GROUP

    def shortHelpString(self):
        return self.tr(self.HELP)

    def helpUrl(self):
        return "https://github.com/Limina-Agency/wayfarer/blob/main/wayfarer-qgis/README.md"

    def icon(self):
        from ..plugin import plugin_icon

        return plugin_icon()

    # -- shared parameters ------------------------------------------------

    def add_package_parameter(self):
        param = QgsProcessingParameterFile(
            self.PACKAGE,
            self.tr("Routing package (routing.mrt)"),
            behavior=QgsProcessingParameterFile.File,
            fileFilter=self.tr("Wayfarer routing packages (*.mrt);;All files (*.*)"),
            defaultValue=engine.default_package_path() or None,
        )
        self.addParameter(param)

    def add_profile_parameter(self, default="wheeled", name=None, label=None):
        keys = engine.PROFILE_KEYS
        self.addParameter(
            QgsProcessingParameterEnum(
                name or self.PROFILE,
                label or self.tr("Travel profile"),
                options=[self.tr(label) for _, label in engine.PROFILES],
                defaultValue=keys.index(default),
            )
        )

    def add_overlay_parameters(self, label=None, optional=True):
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.OVERLAYS,
                label or self.tr("Closures and other overlays (polygons, lines or points)"),
                types=[QgsProcessing.TypeVectorAnyGeometry],
                optional=optional,
            )
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.OVERLAY_POLICY,
                self.tr("Overlay policy, when a feature has no 'policy' field"),
                options=[
                    self.tr("Closed (no go)"),
                    self.tr("Slow going (cost x2)"),
                    self.tr("Warning only"),
                    self.tr("Faster (discount)"),
                    self.tr("Opened"),
                ],
                defaultValue=0,
            )
        )

    def add_routing_options(self, snap=True, traffic=True, vehicle=True):
        """The advanced options every routing tool shares. ``traffic`` adds
        the traffic speeds inputs (for the requests that take them) and
        ``vehicle`` the truck and bicycle options."""
        advanced = []
        for key, label in (
            (self.AVOID_MOTORWAYS, "Avoid motorways (0 to 1)"),
            (self.AVOID_TOLLS, "Avoid tolls (0 to 1)"),
            (self.AVOID_FERRIES, "Avoid ferries (0 to 1)"),
        ):
            advanced.append(
                QgsProcessingParameterNumber(
                    key,
                    self.tr(label),
                    type=QgsProcessingParameterNumber.Double,
                    minValue=0.0,
                    maxValue=1.0,
                    defaultValue=0.0,
                )
            )
        if snap:
            advanced.append(
                QgsProcessingParameterNumber(
                    self.SNAP_RADIUS,
                    self.tr("Snapping radius to the road network (m)"),
                    type=QgsProcessingParameterNumber.Integer,
                    minValue=1,
                    maxValue=10000,
                    defaultValue=75,
                )
            )
        advanced.append(
            QgsProcessingParameterString(
                self.DEPARTURE,
                self.tr(
                    "Departure time for traffic speeds, conditional restrictions and timed "
                    "overlays (ISO 8601, e.g. 2026-12-08T08:00:00+01:00; empty: none apply)"
                ),
                optional=True,
            )
        )
        if traffic:
            advanced.append(
                QgsProcessingParameterFeatureSource(
                    self.TRAFFIC_LAYER,
                    self.tr(
                        "Traffic speeds: a layer or table of rules (factor or speed_kph, "
                        "road_class, days, start, end...)"
                    ),
                    types=[QgsProcessing.TypeVector],
                    optional=True,
                )
            )
            advanced.append(
                QgsProcessingParameterFile(
                    self.TRAFFIC_FILE,
                    self.tr("Traffic speeds file (.csv or .json)"),
                    behavior=QgsProcessingParameterFile.File,
                    fileFilter=self.tr("Traffic speeds (*.csv *.json);;All files (*.*)"),
                    optional=True,
                )
            )
        if vehicle:
            advanced.extend(self._vehicle_parameters())
        advanced.append(
            QgsProcessingParameterString(
                self.OPTIONS_JSON,
                self.tr("Extra route options as JSON (RouteOptions, merged over the above)"),
                optional=True,
                multiLine=True,
            )
        )
        for param in advanced:
            param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
            self.addParameter(param)

    def _vehicle_parameters(self):
        def number(key, label, minimum, maximum):
            return QgsProcessingParameterNumber(
                key,
                self.tr(label),
                type=QgsProcessingParameterNumber.Double,
                minValue=minimum,
                maxValue=maximum,
                optional=True,
            )

        return [
            number(self.TOP_SPEED, "Top speed of the vehicle (km/h; empty: the profile's)", 1.0, 300.0),
            number(self.TRUCK_HEIGHT, "Truck: height (m; empty: 4.0)", 0.5, 10.0),
            number(self.TRUCK_WIDTH, "Truck: width (m; empty: 2.55)", 0.5, 6.0),
            number(self.TRUCK_LENGTH, "Truck: length (m; empty: 16.5)", 1.0, 50.0),
            number(self.TRUCK_WEIGHT, "Truck: gross weight (t; empty: 40)", 0.5, 200.0),
            number(self.TRUCK_AXLE_LOAD, "Truck: heaviest axle load (t; empty: 11.5)", 0.5, 50.0),
            QgsProcessingParameterEnum(
                self.TRUCK_HAZMAT,
                self.tr("Truck: dangerous goods carried"),
                options=[self.tr(label) for _, label in HAZMAT_CLASSES],
                allowMultiple=True,
                optional=True,
            ),
            QgsProcessingParameterEnum(
                self.TRUCK_TUNNEL,
                self.tr("Truck: ADR tunnel restriction code of the load"),
                options=[self.tr("None")] + ["B", "C", "D", "E"],
                defaultValue=0,
            ),
            QgsProcessingParameterEnum(
                self.BICYCLE_TYPE,
                self.tr("Bicycle: type"),
                options=[self.tr(label) for _, label in BICYCLE_TYPES],
                defaultValue=1,
            ),
            number(
                self.BICYCLE_SPEED, "Bicycle: cruising speed on smooth asphalt (km/h; empty: the type's)", 3.0, 60.0
            ),
            number(
                self.BICYCLE_USE_ROADS,
                "Bicycle: willingness to ride with cars, 0 (quiet streets) to 1 (empty: 0.5)",
                0.0,
                1.0,
            ),
        ]

    # -- reading shared parameters ----------------------------------------

    def package(self, parameters, context):
        path = self.parameterAsFile(parameters, self.PACKAGE, context)
        try:
            return engine.open_package(path)
        except native.LibraryNotFound as error:
            raise QgsProcessingException(str(error))
        except native.WayfarerError as error:
            raise QgsProcessingException(self.tr("Could not open the package: ") + str(error))

    def profile(self, parameters, context, name=None):
        index = self.parameterAsEnum(parameters, name or self.PROFILE, context)
        return engine.PROFILE_KEYS[index]

    def overlays(self, parameters, context, feedback):
        if self.OVERLAYS not in [p.name() for p in self.parameterDefinitions()]:
            return []
        source = self.parameterAsSource(parameters, self.OVERLAYS, context)
        if source is None:
            return []
        policy_index = self.parameterAsEnum(parameters, self.OVERLAY_POLICY, context)
        overlays = geo.overlays_from_source(
            source, context, feedback, policy=engine.OVERLAY_POLICIES[policy_index]
        )
        if overlays:
            feedback.pushInfo(self.tr("{} overlays from the overlay layer.").format(len(overlays)))
        return overlays

    def departure_ms(self, parameters, context):
        if self.DEPARTURE not in [p.name() for p in self.parameterDefinitions()]:
            return None
        text = (self.parameterAsString(parameters, self.DEPARTURE, context) or "").strip()
        if not text:
            return None
        try:
            when = datetime.datetime.fromisoformat(text.replace("Z", "+00:00"))
        except ValueError:
            raise QgsProcessingException(self.tr("Departure time '{}' is not ISO 8601.").format(text))
        if when.tzinfo is None:
            when = when.replace(tzinfo=datetime.timezone.utc)
        return int(when.timestamp() * 1000)

    def route_options(self, parameters, context):
        names = [p.name() for p in self.parameterDefinitions()]
        options = {}
        costing = {}
        for key, option in (
            (self.AVOID_MOTORWAYS, "avoidMotorways"),
            (self.AVOID_TOLLS, "avoidTolls"),
            (self.AVOID_FERRIES, "avoidFerries"),
        ):
            if key in names:
                value = self.parameterAsDouble(parameters, key, context)
                if value:
                    costing[option] = value
        costing.update(self.vehicle_costing(parameters, context, names))
        if costing:
            options["costing"] = costing
        if self.SNAP_RADIUS in names:
            radius = self.parameterAsInt(parameters, self.SNAP_RADIUS, context)
            if radius and radius != 75:
                options["maxCorrelationDistanceM"] = radius
        if self.OPTIONS_JSON in names:
            text = (self.parameterAsString(parameters, self.OPTIONS_JSON, context) or "").strip()
            if text:
                try:
                    extra = json.loads(text)
                except ValueError as error:
                    raise QgsProcessingException(self.tr("Extra route options: ") + str(error))
                if not isinstance(extra, dict):
                    raise QgsProcessingException(self.tr("Extra route options must be a JSON object."))
                options = deep_merge(options, extra)
        return options

    def _optional_number(self, parameters, key, context):
        """An optional number parameter, None when left empty."""
        value = parameters.get(key)
        if value is None or value == "":
            return None
        return self.parameterAsDouble(parameters, key, context)

    def vehicle_costing(self, parameters, context, names=None):
        """The costing fields of the vehicle options that were set."""
        names = names if names is not None else [p.name() for p in self.parameterDefinitions()]
        if self.TRUCK_HEIGHT not in names:
            return {}
        costing = {}
        top = self._optional_number(parameters, self.TOP_SPEED, context)
        if top:
            costing["topSpeedKph"] = top
        truck = {}
        for key, field in (
            (self.TRUCK_HEIGHT, "heightM"),
            (self.TRUCK_WIDTH, "widthM"),
            (self.TRUCK_LENGTH, "lengthM"),
            (self.TRUCK_WEIGHT, "weightT"),
            (self.TRUCK_AXLE_LOAD, "axleLoadT"),
        ):
            value = self._optional_number(parameters, key, context)
            if value:
                truck[field] = value
        hazmat = self.parameterAsEnums(parameters, self.TRUCK_HAZMAT, context)
        if hazmat:
            truck["hazmat"] = [HAZMAT_CLASSES[i][0] for i in hazmat]
        tunnel = self.parameterAsEnum(parameters, self.TRUCK_TUNNEL, context)
        if tunnel:
            truck["adrTunnelCode"] = "BCDE"[tunnel - 1]
        if truck:
            costing["truck"] = truck
        bicycle = {}
        kind = self.parameterAsEnum(parameters, self.BICYCLE_TYPE, context)
        if BICYCLE_TYPES[kind][0] != "hybrid":
            bicycle["bicycleType"] = BICYCLE_TYPES[kind][0]
        speed = self._optional_number(parameters, self.BICYCLE_SPEED, context)
        if speed:
            bicycle["cyclingSpeedKph"] = speed
        roads = self._optional_number(parameters, self.BICYCLE_USE_ROADS, context)
        if roads is not None:
            bicycle["useRoads"] = roads
        if bicycle:
            costing["bicycle"] = bicycle
        return costing

    def traffic_speeds(self, parameters, context, feedback):
        """The traffic speeds document from the layer and the file, or None."""
        names = [p.name() for p in self.parameterDefinitions()]
        if self.TRAFFIC_FILE not in names:
            return None
        documents = []
        path = self.parameterAsFile(parameters, self.TRAFFIC_FILE, context)
        if path:
            try:
                documents.append(traffic.load_file(path))
            except (OSError, traffic.TrafficSpeedsError) as error:
                raise QgsProcessingException(self.tr("Traffic speeds: ") + str(error))
        source = self.parameterAsSource(parameters, self.TRAFFIC_LAYER, context)
        if source is not None:
            try:
                rules = geo.traffic_rules_from_source(source, context, feedback)
            except traffic.TrafficSpeedsError as error:
                raise QgsProcessingException(self.tr("Traffic speeds: ") + str(error))
            documents.append(traffic.document(rules, source.sourceName()))
        speeds = traffic.merge(documents)
        if speeds is not None:
            feedback.pushInfo(self.tr("{} traffic speed rules.").format(len(speeds["rules"])))
            if self.departure_ms(parameters, context) is None and any(
                rule.get("times") for rule in speeds["rules"]
            ):
                raise QgsProcessingException(
                    self.tr(
                        "Some traffic speed rules apply only in time bands (days, start, end): "
                        "set a departure time in the advanced options."
                    )
                )
        return speeds

    def base_request(self, parameters, context, feedback, profile=None, overlays=None):
        """The fields every request shares: profile, options, overlays and
        departure time."""
        request = {"profile": profile or self.profile(parameters, context)}
        options = self.route_options(parameters, context)
        if options:
            request["options"] = options
        if overlays is None:
            overlays = self.overlays(parameters, context, feedback)
        if overlays:
            request["overlays"] = overlays
        departure = self.departure_ms(parameters, context)
        if departure is not None:
            request["departureAtMs"] = departure
        speeds = self.traffic_speeds(parameters, context, feedback)
        if speeds is not None:
            request["trafficSpeeds"] = speeds
        return request

    # -- running requests -------------------------------------------------

    def call(self, feedback, method, request, cancellable=True):
        """Runs ``method(request, cancel)``; Cancel in Processing stops it."""
        if feedback.isCanceled():
            raise QgsProcessingException(self.tr("Cancelled."))
        if not cancellable:
            return method(request)
        token = engine.library().cancel_token()
        feedback.canceled.connect(token.cancel)
        try:
            return method(request, token)
        except native.WayfarerError as error:
            if error.cancelled:
                raise QgsProcessingException(self.tr("Cancelled."))
            raise
        finally:
            try:
                feedback.canceled.disconnect(token.cancel)
            except TypeError:
                pass
            token.free()

    def try_call(self, feedback, method, request, cancellable=True):
        """:meth:`call`, with request failures (no path, no candidate) as
        ``(None, error)`` instead of an exception."""
        try:
            return self.call(feedback, method, request, cancellable), None
        except native.WayfarerError as error:
            if error.status in (native.ROUTE_ERROR,):
                return None, error
            raise QgsProcessingException(str(error))

    def must_call(self, feedback, method, request, cancellable=True):
        try:
            return self.call(feedback, method, request, cancellable)
        except native.WayfarerError as error:
            raise QgsProcessingException(str(error))

    def sink(self, parameters, name, context, fields, wkb_type):
        sink, dest_id = self.parameterAsSink(
            parameters, name, context, fields, wkb_type, geo.wgs84()
        )
        if sink is None:
            raise QgsProcessingException(self.invalidSinkError(parameters, name))
        return sink, dest_id

    @staticmethod
    def add_feature(sink, feature):
        sink.addFeature(feature, QgsFeatureSink.FastInsert)


def deep_merge(base, extra):
    merged = dict(base)
    for key, value in extra.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = deep_merge(merged[key], value)
        else:
            merged[key] = value
    return merged


def optional_bool_param(name, label, default=False, advanced=False):
    param = QgsProcessingParameterBoolean(name, label, defaultValue=default)
    if advanced:
        param.setFlags(param.flags() | QgsProcessingParameterDefinition.FlagAdvanced)
    return param


def parse_number_list(text, what):
    values = []
    for part in str(text).replace(";", ",").split(","):
        part = part.strip()
        if not part:
            continue
        try:
            value = float(part)
        except ValueError:
            raise QgsProcessingException("{} '{}' is not a number.".format(what, part))
        if value <= 0:
            raise QgsProcessingException("{} must be above zero.".format(what))
        values.append(value)
    if not values:
        raise QgsProcessingException("Give at least one {}.".format(what.lower()))
    return sorted(set(values))
