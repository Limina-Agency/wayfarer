"""Wayfarer offline routing for QGIS.

``native`` (the C library binding) imports nothing from QGIS, so it can be
used and tested on its own; everything else needs QGIS.
"""


def classFactory(iface):  # noqa: N802 (QGIS's name)
    from .plugin import WayfarerPlugin

    return WayfarerPlugin(iface)
