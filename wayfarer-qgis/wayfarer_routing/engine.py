"""The plugin's shared state: settings, the loaded library and open packages.

Packages are opened once and shared by every algorithm run and the routing
panel (a package handle may serve requests on several threads at once). A
package whose file changed on disk is opened again on its next use.
"""

import os
import threading

from qgis.core import QgsSettings

from . import native

SETTINGS_PREFIX = "wayfarer/"

PROFILES = [
    ("wheeled", "Car"),
    ("truck", "Truck"),
    ("bicycle", "Bicycle"),
    ("on_foot", "On foot"),
    ("emergency", "Emergency vehicle"),
    ("tracked", "Tracked vehicle"),
    ("legged", "Legged (pack animal)"),
]
PROFILE_KEYS = [key for key, _ in PROFILES]

OVERLAY_POLICIES = ["no_go", "slow_go", "warning", "discount", "open"]


def setting(key, default=None):
    return QgsSettings().value(SETTINGS_PREFIX + key, default)


def set_setting(key, value):
    QgsSettings().setValue(SETTINGS_PREFIX + key, value)


def library_path_setting():
    return setting("libraryPath", "") or None


def default_package_path():
    return setting("packagePath", "") or ""


def library():
    """The Wayfarer library, loaded from the configured path."""
    return native.load(library_path_setting())


class _PackageCache:
    def __init__(self):
        self._lock = threading.Lock()
        self._open = {}

    def get(self, path):
        if not path:
            raise native.WayfarerError(
                native.INVALID_ARGUMENT,
                {
                    "code": "no_package",
                    "message": "No routing package chosen. Pick a routing.mrt file, "
                    "or compile one from an .osm.pbf extract first.",
                },
            )
        path = os.path.abspath(path)
        try:
            stamp = os.stat(path)
            key_stamp = (stamp.st_mtime_ns, stamp.st_size)
        except OSError:
            raise native.WayfarerError(
                native.PACKAGE_ERROR,
                {"code": "not_found", "message": "No routing package at {}".format(path)},
            )
        with self._lock:
            entry = self._open.get(path)
            if entry is not None and entry[0] == key_stamp:
                return entry[1]
            # A replaced file: the old handle keeps reading the old package
            # until every request using it returns; it is closed when the
            # last reference goes.
            package = library().open(path, {"memoryProfile": "desktop"})
            self._open[path] = (key_stamp, package)
            return package

    def close_all(self):
        with self._lock:
            self._open.clear()


PACKAGES = _PackageCache()


def open_package(path):
    return PACKAGES.get(path)
