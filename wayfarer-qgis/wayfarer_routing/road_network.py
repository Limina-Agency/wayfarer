"""Road lines with OSM tags in, OpenStreetMap nodes, ways and relations out.

This is how the plugin builds a routing package from layers someone edited
in QGIS: the lines become OSM ways, and the compiler, which reads ``.osm.pbf``
only, gets a file it reads like any extract. Imports nothing from QGIS, so it
also runs (and is tested) without it.

Topology comes from coordinates, as in the GIS layers it starts from: two
lines that share a vertex (to the 1e-7 degree OSM stores) share a node there,
which is what a junction is. Lines that cross without a shared vertex stay
apart, as bridges and tunnels must. A line end that misses another line by a
little (drawn without snapping) is joined to it when ``connect_ends_m`` is
set: to that line's nearest vertex, or to a new vertex inserted on it. Only
lines without an OSM id (drawn in QGIS, or from a layer that never was OSM)
move; the extract's own lines keep the topology OSM gave them.

Turn restrictions and road routes (refs for guidance) can come from the
extract the layers were made from: the relations name ways by the OSM id the
lines keep in ``osm_id``, and the via node is found again as the vertex the
``from`` and ``to`` lines share. A restriction on a way that was deleted, or
redrawn so the lines no longer meet, is dropped and counted.
"""

import math

# The keys that make a line a road for the compiler (``is_road_way``).
FERRY_ROUTES = ("ferry", "shuttle_train")
EARTH_M_PER_DEG = 111319.49
GRID_CELL_M = 10.0
COARSE_CELL_M = 1000.0
DEFAULT_LAYER = "0"


def is_road(tags):
    return "highway" in tags or tags.get("route") in FERRY_ROUTES


def keep_relation(tags):
    """The relations worth carrying from an original extract."""
    kind = tags.get("type", "")
    if kind == "restriction" or kind.startswith("restriction:"):
        return True
    return kind == "route" and tags.get("route") in ("road",) + FERRY_ROUTES


def parse_hstore(text):
    """GDAL's ``other_tags`` (``"key"=>"value","k2"=>"v2"``) as a dict.

    Quotes and backslashes inside keys and values are escaped with a
    backslash; anything that does not parse ends the read (what came before
    is kept)."""
    tags = {}
    if not text:
        return tags
    text = str(text)
    pos = 0
    end = len(text)

    def quoted(pos):
        if pos >= end or text[pos] != '"':
            return None, pos
        pos += 1
        out = []
        while pos < end:
            char = text[pos]
            if char == "\\" and pos + 1 < end:
                out.append(text[pos + 1])
                pos += 2
                continue
            if char == '"':
                return "".join(out), pos + 1
            out.append(char)
            pos += 1
        return None, pos

    while pos < end:
        while pos < end and text[pos] in " ,":
            pos += 1
        if pos >= end:
            break
        key, pos = quoted(pos)
        if key is None:
            break
        while pos < end and text[pos] == " ":
            pos += 1
        if text[pos : pos + 2] != "=>":
            break
        pos += 2
        while pos < end and text[pos] == " ":
            pos += 1
        if text[pos : pos + 4] == "NULL":
            pos += 4
            continue
        value, pos = quoted(pos)
        if value is None:
            break
        tags[key] = value
    return tags


def node_key(lng, lat):
    return (int(round(lat * 1e7)), int(round(lng * 1e7)))


def _key_lng_lat(key):
    return key[1] / 1e7, key[0] / 1e7


def _plane(tags):
    """What keeps a line end from being joined to another line: its layer,
    and whether it is a bridge or tunnel."""
    bridge = tags.get("bridge", "no") not in ("no", "")
    tunnel = tags.get("tunnel", "no") not in ("no", "")
    return (tags.get("layer", DEFAULT_LAYER), bridge, tunnel)


class _Way:
    __slots__ = ("source_id", "tags", "keys", "plane", "inserts")

    def __init__(self, source_id, tags, keys):
        self.source_id = source_id
        self.tags = tags
        self.keys = keys
        self.plane = _plane(tags)
        self.inserts = []  # (segment index, t, key)


class RoadNetwork:
    """Collects road lines and node tags, then :meth:`build` gives the OSM
    objects.

    ``connect_ends_m``: join an end of a line without an OSM id that touches
    no other line to the nearest line within this many metres (0: never).
    """

    def __init__(self, connect_ends_m=1.0):
        self.connect_ends_m = float(connect_ends_m or 0.0)
        self._ways = []
        self._node_tags = []
        self._relations = []
        self._node_locations = {}
        self.report = {
            "linesIn": 0,
            "linesNotRoads": 0,
            "linesTooShort": 0,
            "ways": 0,
            "nodes": 0,
            "idsRenumbered": 0,
            "endsConnected": 0,
            "nodeTagsApplied": 0,
            "nodeTagsUnmatched": 0,
            "relationsIn": 0,
            "relationsKept": 0,
            "relationsDropped": 0,
        }

    # -- input ------------------------------------------------------------

    def add_line(self, coords, tags, source_id=None):
        """One line: ``coords`` as ``(lng, lat)`` in WGS 84, ``tags`` a dict of
        strings, ``source_id`` the OSM way id it came from (or None for a
        new line). Returns whether it was kept."""
        self.report["linesIn"] += 1
        if not is_road(tags):
            self.report["linesNotRoads"] += 1
            return False
        keys = []
        for lng, lat in coords:
            key = node_key(lng, lat)
            if not keys or keys[-1] != key:
                keys.append(key)
        if len(keys) < 2:
            self.report["linesTooShort"] += 1
            return False
        self._ways.append(_Way(source_id, dict(tags), keys))
        return True

    def add_node_tags(self, lng, lat, tags, tolerance_m=0.5):
        """Tags for the road vertex at (or within ``tolerance_m`` of) a point:
        barriers, traffic signals, crossings. A point on no road is left
        out."""
        if tags:
            self._node_tags.append((lng, lat, dict(tags), float(tolerance_m)))

    def add_relations(self, relations):
        """Relations ``(id, tags, members)`` from the extract the lines were
        made from; only restrictions and road and ferry routes are kept."""
        for relation in relations:
            if keep_relation(relation[1]):
                self._relations.append(relation)

    def unresolved_via_nodes(self):
        """The via node ids of restrictions whose ``from`` and ``to`` lines do
        not share exactly one vertex (a U-turn ban on one way, two ways that
        meet twice): their location must come from the extract, through
        :meth:`add_node_locations`."""
        parts = self._parts()
        ids = []
        for _, tags, members in self._relations:
            if tags.get("type") == "route":
                continue
            via = [ref for kind, ref, role in members if role == "via" and kind == "node"]
            ends = [ref for kind, ref, role in members if role in ("from", "to") and kind == "way"]
            if len(via) != 1 or not ends or any(ref not in parts for ref in ends):
                continue
            if len(self._shared_keys(ends, parts)) != 1:
                ids.append(via[0])
        return ids

    def add_node_locations(self, locations):
        """``{node id: (lat, lng)}`` from the original extract, for
        :meth:`unresolved_via_nodes`."""
        self._node_locations.update(locations)

    def _parts(self):
        parts = {}
        for index, way in enumerate(self._ways):
            if way.source_id is not None:
                parts.setdefault(way.source_id, []).append(index)
        return parts

    def _keys_of(self, ref, parts):
        found = set()
        for index in parts.get(ref, ()):
            found.update(self._ways[index].keys)
        return found

    def _shared_keys(self, refs, parts):
        shared = None
        for ref in refs:
            keys = self._keys_of(ref, parts)
            shared = keys if shared is None else shared & keys
        return shared or set()

    # -- building ---------------------------------------------------------

    def build(self):
        """``(nodes, ways, relations, bbox)`` ready for
        :func:`osm_pbf.write_pbf`, every list sorted by id."""
        if self.connect_ends_m > 0:
            self._connect_ends()
        kept = []
        for way in self._ways:
            # Joined ends can repeat a vertex, or fold a short line onto one.
            way.keys = _with_inserts(way.keys, way.inserts)
            way.inserts = []
            if len(way.keys) >= 2:
                kept.append(way)
            else:
                self.report["linesTooShort"] += 1
        self._ways = kept
        node_ids = {}
        for way in self._ways:
            for key in way.keys:
                if key not in node_ids:
                    node_ids[key] = len(node_ids) + 1
        tags_by_node = self._match_node_tags(node_ids)
        way_ids = self._assign_way_ids()

        nodes = []
        min_lat = min_lng = float("inf")
        max_lat = max_lng = float("-inf")
        for key, node_id in node_ids.items():
            lng, lat = _key_lng_lat(key)
            nodes.append((node_id, lat, lng, tags_by_node.get(key)))
            min_lat, max_lat = min(min_lat, lat), max(max_lat, lat)
            min_lng, max_lng = min(min_lng, lng), max(max_lng, lng)
        ways = sorted(
            (way_ids[index], way.tags, [node_ids[k] for k in way.keys])
            for index, way in enumerate(self._ways)
        )
        relations = self._map_relations(node_ids, way_ids)
        self.report["nodes"] = len(nodes)
        self.report["ways"] = len(ways)
        bbox = (min_lng, min_lat, max_lng, max_lat) if nodes else None
        return nodes, ways, relations, bbox

    def _assign_way_ids(self):
        used = set()
        ids = {}
        pending = []
        for index, way in enumerate(self._ways):
            source = way.source_id
            if source is not None and source > 0 and source not in used:
                ids[index] = source
                used.add(source)
            else:
                if source is not None:
                    self.report["idsRenumbered"] += 1
                pending.append(index)
        next_id = (max(used) if used else 0) + 1
        for index in pending:
            ids[index] = next_id
            next_id += 1
        return ids

    def _connect_ends(self):
        tolerance = self.connect_ends_m
        uses = {}
        for way in self._ways:
            for key in way.keys:
                uses[key] = uses.get(key, 0) + 1
        loose = [
            way.keys[end]
            for way in self._ways
            if way.source_id is None
            for end in (0, -1)
            if uses[way.keys[end]] == 1
        ]
        if not loose:
            return
        grid = _SegmentGrid(self._ways, tolerance, near=loose)
        # Only lines drawn in QGIS (no OSM id) move: a dead end in the extract
        # that happens to stop near another road stays a dead end.
        for index, way in enumerate(self._ways):
            if way.source_id is not None:
                continue
            for end in (0, -1):
                key = way.keys[end]
                if uses.get(key, 0) != 1:
                    continue
                hit = grid.nearest(key, tolerance, skip_way=index, plane=way.plane)
                if hit is None:
                    continue
                target_index, segment, t, target_key = hit
                target = self._ways[target_index]
                if target_key is None:
                    # A new vertex on the target line, where the end meets it.
                    a, b = target.keys[segment], target.keys[segment + 1]
                    target_key = (
                        int(round(a[0] + (b[0] - a[0]) * t)),
                        int(round(a[1] + (b[1] - a[1]) * t)),
                    )
                    if target_key not in (a, b):
                        target.inserts.append((segment, t, target_key))
                uses[key] -= 1
                uses[target_key] = uses.get(target_key, 0) + 1
                way.keys[end] = target_key
                self.report["endsConnected"] += 1

    def _match_node_tags(self, node_ids):
        tags_by_node = {}
        if not self._node_tags:
            return tags_by_node
        pending = []
        for lng, lat, tags, tolerance in self._node_tags:
            key = node_key(lng, lat)
            if key in node_ids:
                tags_by_node.setdefault(key, {}).update(tags)
                self.report["nodeTagsApplied"] += 1
            else:
                pending.append((key, tags, tolerance))
        if pending:
            index = _VertexGrid(node_ids, [key for key, _, _ in pending])
            for key, tags, tolerance in pending:
                found = index.nearest(key, tolerance)
                if found is None:
                    self.report["nodeTagsUnmatched"] += 1
                    continue
                tags_by_node.setdefault(found, {}).update(tags)
                self.report["nodeTagsApplied"] += 1
        return tags_by_node

    def _map_relations(self, node_ids, way_ids):
        parts = self._parts()
        out = []
        for relation_id, tags, members in self._relations:
            self.report["relationsIn"] += 1
            kind = tags.get("type", "")
            if kind == "route":
                mapped = self._map_route(members, parts, way_ids)
            else:
                mapped = self._map_restriction(members, parts, node_ids, way_ids)
            if mapped:
                out.append((relation_id, dict(tags), mapped))
                self.report["relationsKept"] += 1
            else:
                self.report["relationsDropped"] += 1
        out.sort(key=lambda relation: relation[0])
        return out

    def _map_route(self, members, parts, way_ids):
        mapped = []
        for kind, ref, role in members:
            if kind != "way":
                continue
            for index in parts.get(ref, ()):
                mapped.append(("way", way_ids[index], role))
        return mapped

    def _map_restriction(self, members, parts, node_ids, way_ids):
        froms = [ref for kind, ref, role in members if role == "from" and kind == "way"]
        tos = [ref for kind, ref, role in members if role == "to" and kind == "way"]
        via_nodes = [ref for kind, ref, role in members if role == "via" and kind == "node"]
        via_ways = [ref for kind, ref, role in members if role == "via" and kind == "way"]
        if not froms or not tos or (bool(via_nodes) == bool(via_ways)) or len(via_nodes) > 1:
            return None

        def part_touching(ref, keys):
            hits = [i for i in parts.get(ref, ()) if keys & set(self._ways[i].keys)]
            return hits[0] if len(hits) == 1 else None

        mapped = []
        if via_nodes:
            shared = self._shared_keys(froms + tos, parts)
            location = self._node_locations.get(via_nodes[0])
            if location is not None:
                key = node_key(location[1], location[0])
                shared = {key} if key in shared else set()
            if len(shared) != 1:
                return None
            via = shared
            via_members = [("node", node_ids[next(iter(shared))], "via")]
        else:
            via_members = []
            via = set()
            for ref in via_ways:
                if len(parts.get(ref, ())) != 1:
                    return None
                index = parts[ref][0]
                via_members.append(("way", way_ids[index], "via"))
                via.update(self._ways[index].keys)
        for ref in froms:
            index = part_touching(ref, via)
            if index is None:
                return None
            mapped.append(("way", way_ids[index], "from"))
        mapped.extend(via_members)
        for ref in tos:
            index = part_touching(ref, via)
            if index is None:
                return None
            mapped.append(("way", way_ids[index], "to"))
        return mapped


def _with_inserts(keys, inserts):
    by_segment = {}
    for segment, t, key in inserts:
        by_segment.setdefault(segment, []).append((t, key))
    out = []
    for index, key in enumerate(keys):
        if not out or out[-1] != key:
            out.append(key)
        for _, inserted in sorted(by_segment.get(index, ())):
            if out[-1] != inserted:
                out.append(inserted)
    return out


def _metres(key, origin_lat_rad):
    """A node key in metres on a plane tangent at ``origin_lat_rad``."""
    return (
        key[1] / 1e7 * EARTH_M_PER_DEG * math.cos(origin_lat_rad),
        key[0] / 1e7 * EARTH_M_PER_DEG,
    )


def _distance_m(a, b):
    lat = math.radians((a[0] + b[0]) / 2e7)
    ax, ay = _metres(a, lat)
    bx, by = _metres(b, lat)
    return math.hypot(ax - bx, ay - by)


class _VertexGrid:
    """Road vertices in cells of about 2 m, in integer coordinates, for
    finding the vertex a point stands on."""

    def __init__(self, keys, near):
        """``keys``: every vertex; only those in a cell next to one of the
        ``near`` points' cells are entered."""
        lats = [k[0] for k in near]
        lat0 = math.radians(sum(lats) / len(lats) / 1e7) if lats else 0.0
        metres_per_unit = EARTH_M_PER_DEG / 1e7
        self._lat_step = max(1, int(2.0 / metres_per_unit))
        self._lng_step = max(1, int(2.0 / (metres_per_unit * max(math.cos(lat0), 0.01))))
        self._cells = {}
        lat_step, lng_step = self._lat_step, self._lng_step
        wanted = set()
        for key in near:
            cy, cx = key[0] // lat_step, key[1] // lng_step
            for dy in (-1, 0, 1):
                for dx in (-1, 0, 1):
                    wanted.add((cy + dy, cx + dx))
        for key in keys:
            cell = (key[0] // lat_step, key[1] // lng_step)
            if cell in wanted:
                self._cells.setdefault(cell, []).append(key)

    def nearest(self, key, tolerance):
        reach = int(math.ceil(tolerance / 2.0))
        cy, cx = key[0] // self._lat_step, key[1] // self._lng_step
        found = None
        best = tolerance
        for dy in range(-reach, reach + 1):
            for dx in range(-reach, reach + 1):
                for candidate in self._cells.get((cy + dy, cx + dx), ()):
                    distance = _distance_m(key, candidate)
                    if distance <= best:
                        best, found = distance, candidate
        return found


class _SegmentGrid:
    """Every segment of every line in a grid of small cells, for finding the
    line nearest a loose end. A segment is entered in the cells it passes
    through (sampled along it), not every cell of its bounding box, so a
    long straight segment costs its length, not its area."""

    def __init__(self, ways, tolerance, near):
        self._ways = ways
        self._cells = {}
        self._size = max(GRID_CELL_M, 2.0 * tolerance)
        # One longitude scale for the whole grid: the mean latitude's.
        lats = [k[0] for way in ways for k in (way.keys[0], way.keys[-1])]
        self._lat0 = math.radians(sum(lats) / len(lats) / 1e7) if lats else 0.0
        size = self._size
        cells = self._cells
        # Only segments near the ends that will be looked up are entered: a
        # coarse grid of the queries rejects the rest by bounding box.
        coarse = COARSE_CELL_M
        wanted = set()
        for key in near:
            x, y = _metres(key, self._lat0)
            wanted.add((int(x // coarse), int(y // coarse)))
        reach = int(math.ceil(size / coarse))
        for way_index, way in enumerate(ways):
            points = [_metres(k, self._lat0) for k in way.keys]
            for segment in range(len(points) - 1):
                (ax, ay), (bx, by) = points[segment], points[segment + 1]
                x0, x1 = int(min(ax, bx) // coarse), int(max(ax, bx) // coarse)
                y0, y1 = int(min(ay, by) // coarse), int(max(ay, by) // coarse)
                if not any(
                    (cx, cy) in wanted
                    for cx in range(x0 - reach, x1 + reach + 1)
                    for cy in range(y0 - reach, y1 + reach + 1)
                ):
                    continue
                steps = int(math.hypot(bx - ax, by - ay) / (size * 0.5)) + 1
                entry = (way_index, segment)
                last = None
                for step in range(steps + 1):
                    t = step / steps
                    cell = (int((ax + (bx - ax) * t) // size), int((ay + (by - ay) * t) // size))
                    if cell != last:
                        bucket = cells.setdefault(cell, [])
                        if not bucket or bucket[-1] != entry:
                            bucket.append(entry)
                        last = cell

    def nearest(self, key, tolerance, skip_way, plane):
        """``(way, segment, t, vertex key or None)`` of the nearest segment
        within ``tolerance`` metres on another line in the same plane; the
        vertex key when the nearest point is (within the tolerance of) one of
        the segment's ends, which is preferred to splitting the segment."""
        px, py = _metres(key, self._lat0)
        best = None
        best_distance = tolerance
        seen = set()
        size = self._size
        # A segment passing within the tolerance crosses a cell next to the
        # point's (the cell is at least twice the tolerance wide).
        cx, cy = int(px // size), int(py // size)
        for dx in (-1, 0, 1):
            for dy in (-1, 0, 1):
                for way_index, segment in self._cells.get((cx + dx, cy + dy), ()):
                    if way_index == skip_way or (way_index, segment) in seen:
                        continue
                    seen.add((way_index, segment))
                    way = self._ways[way_index]
                    if way.plane != plane:
                        continue
                    a, b = way.keys[segment], way.keys[segment + 1]
                    ax, ay = _metres(a, self._lat0)
                    bx, by = _metres(b, self._lat0)
                    dxs, dys = bx - ax, by - ay
                    length2 = dxs * dxs + dys * dys
                    t = 0.0 if length2 == 0 else ((px - ax) * dxs + (py - ay) * dys) / length2
                    t = min(1.0, max(0.0, t))
                    distance = math.hypot(px - (ax + t * dxs), py - (ay + t * dys))
                    if distance <= best_distance:
                        best_distance = distance
                        best = (way_index, segment, t)
        if best is None:
            return None
        way_index, segment, t = best
        way = self._ways[way_index]
        a, b = way.keys[segment], way.keys[segment + 1]
        # Prefer an existing vertex when it is within the tolerance too.
        near = [(_distance_m(key, v), v) for v in (a, b)]
        distance, vertex = min(near)
        if distance <= tolerance:
            return way_index, segment, t, vertex
        return way_index, segment, t, None
