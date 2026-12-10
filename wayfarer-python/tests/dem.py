"""A synthetic DEM for the terrain tests: a tiled float32 GeoTIFF in EPSG:4326,
written by hand so the tests need no GDAL."""

from __future__ import annotations

import struct
from collections.abc import Callable
from pathlib import Path


def write_dem(
    path: Path,
    west: float,
    north: float,
    cols: int,
    rows: int,
    px: float,
    height: Callable[[int, int], float],
) -> None:
    """Writes a DEM of ``cols`` by ``rows`` pixels of ``px`` degrees whose
    north-west corner is (``west``, ``north``): ``height(row, col)`` metres,
    in uncompressed 256-pixel tiles."""
    tile = 256
    across, down = -(-cols // tile), -(-rows // tile)
    tiles = []
    for tr in range(down):
        for tc in range(across):
            values = []
            for y in range(tile):
                for x in range(tile):
                    r, c = tr * tile + y, tc * tile + x
                    values.append(height(r, c) if r < rows and c < cols else 0.0)
            tiles.append(struct.pack(f"<{len(values)}f", *values))
    keys = [1, 1, 0, 3, 1024, 0, 1, 2, 1025, 0, 1, 1, 2048, 0, 1, 4326]
    entries = [
        (256, 3, [cols]),
        (257, 3, [rows]),
        (258, 3, [32]),
        (259, 3, [1]),
        (262, 3, [1]),
        (277, 3, [1]),
        (284, 3, [1]),
        (317, 3, [1]),
        (322, 3, [tile]),
        (323, 3, [tile]),
        (324, 4, None),
        (325, 4, [len(t) for t in tiles]),
        (339, 3, [3]),
        (33550, 12, [px, px, 0.0]),
        (33922, 12, [0.0, 0.0, 0.0, west, north, 0.0]),
        (34735, 3, keys),
        (42113, 2, b"nan\0"),
    ]
    fmt = {3: "H", 4: "I", 12: "d"}
    ifd_at = 8
    extra_at = ifd_at + 2 + 12 * len(entries) + 4
    # The values too large to inline go after the directory, then the tiles.

    def blob_len(ty, vals):
        return len(vals) if ty == 2 else struct.calcsize(f"<{len(vals)}{fmt[ty]}")

    sizes = [
        blob_len(ty, vals if vals is not None else [0] * len(tiles)) for _, ty, vals in entries
    ]
    data_at = extra_at + sum(s for s in sizes if s > 4)
    offsets, at = [], data_at
    for t in tiles:
        offsets.append(at)
        at += len(t)
    out = bytearray(b"II" + struct.pack("<HI", 42, ifd_at))
    body = bytearray(struct.pack("<H", len(entries)))
    extra = bytearray()
    for tag, ty, vals in entries:
        if vals is None:
            vals = offsets
        raw = bytes(vals) if ty == 2 else struct.pack(f"<{len(vals)}{fmt[ty]}", *vals)
        body += struct.pack("<HHI", tag, ty, len(vals))
        if len(raw) <= 4:
            body += raw.ljust(4, b"\0")
        else:
            body += struct.pack("<I", extra_at + len(extra))
            extra += raw
    body += struct.pack("<I", 0)
    out += body + extra
    assert len(out) == data_at, (len(out), data_at)
    for t in tiles:
        out += t
    with open(path, "wb") as file:
        file.write(out)
