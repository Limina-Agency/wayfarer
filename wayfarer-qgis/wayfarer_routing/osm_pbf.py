"""A small OpenStreetMap PBF writer and relation reader, in plain Python.

The plugin writes an ``.osm.pbf`` from QGIS layers so the compiler, which
reads PBF only, can build a routing package from edited roads. The format is
the one every OSM tool reads (https://wiki.openstreetmap.org/wiki/PBF_Format):
blocks of up to 8,000 objects, zlib-compressed, nodes as DenseNodes, sorted by
type then id (``Sort.Type_then_ID`` is declared, which the compiler's ingest
uses to narrow its passes).

The reader goes the other way only for relations: it skips node and way
blocks after a glance at their first group, so pulling the turn restrictions
out of a regional extract takes seconds, not the minutes a full decode in
Python would.

Imports nothing from QGIS.
"""

import struct
import zlib

BLOCK_SIZE = 8000
WRITING_PROGRAM = "wayfarer-qgis"
MEMBER_TYPES = ("node", "way", "relation")


# -- encoding ----------------------------------------------------------------


def _varint(value, out):
    """Appends ``value`` (unsigned, or negative as 64-bit two's complement)."""
    if value < 0:
        value += 1 << 64
    while value > 0x7F:
        out.append((value & 0x7F) | 0x80)
        value >>= 7
    out.append(value)


def _zigzag(value):
    return (value << 1) ^ (value >> 63)


def _key(out, field, wire):
    _varint((field << 3) | wire, out)


def _bytes_field(out, field, data):
    _key(out, field, 2)
    _varint(len(data), out)
    out += data


def _varint_field(out, field, value):
    _key(out, field, 0)
    _varint(value, out)


def _encode_varints(values, out):
    """Appends every value as a varint (the hot loop of a write, inlined)."""
    append = out.append
    for value in values:
        if value < 0:
            value += 1 << 64
        while value > 0x7F:
            append((value & 0x7F) | 0x80)
            value >>= 7
        append(value)


def _delta_zigzag(values):
    last = 0
    out = []
    append = out.append
    for value in values:
        delta = value - last
        last = value
        append((delta << 1) ^ (delta >> 63))
    return out


def _packed(out, field, values, signed_delta=False):
    """A packed repeated varint field; ``signed_delta`` delta-codes and
    zigzags (``sint64`` with DELTA coding)."""
    if not values:
        return
    body = bytearray()
    _encode_varints(_delta_zigzag(values) if signed_delta else values, body)
    _bytes_field(out, field, body)


class _StringTable:
    def __init__(self):
        self._index = {"": 0}
        self._strings = [b""]

    def __call__(self, text):
        index = self._index.get(text)
        if index is None:
            index = len(self._strings)
            self._index[text] = index
            self._strings.append(text.encode("utf-8"))
        return index

    def encode(self):
        out = bytearray()
        for data in self._strings:
            _bytes_field(out, 1, data)
        return out


def _coord(degrees):
    """Degrees as the format's default 100-nanodegree units."""
    return int(round(degrees * 1e7))


class PbfWriter:
    """Writes nodes, then ways, then relations, each in ascending id order.

    ``nodes`` are ``(id, lat, lng, tags)``, ``ways`` ``(id, tags, node_ids)``
    and ``relations`` ``(id, tags, [(type, ref, role)])`` with ``type`` one of
    ``"node"``, ``"way"``, ``"relation"``; ``tags`` is a dict of strings.
    """

    def __init__(self, path):
        self._file = open(path, "wb")

    def close(self):
        self._file.close()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def _blob(self, kind, payload):
        blob = bytearray()
        _varint_field(blob, 2, len(payload))
        _bytes_field(blob, 3, zlib.compress(bytes(payload), 6))
        header = bytearray()
        _bytes_field(header, 1, kind.encode("ascii"))
        _varint_field(header, 3, len(blob))
        self._file.write(struct.pack(">I", len(header)))
        self._file.write(header)
        self._file.write(blob)

    def write_header(self, bbox=None):
        """``bbox`` is ``(min_lng, min_lat, max_lng, max_lat)``."""
        block = bytearray()
        if bbox is not None:
            box = bytearray()
            min_lng, min_lat, max_lng, max_lat = bbox
            # HeaderBBox is in nanodegrees.
            for field, value in ((1, min_lng), (2, max_lng), (3, max_lat), (4, min_lat)):
                _key(box, field, 0)
                _varint(_zigzag(int(round(value * 1e9))), box)
            _bytes_field(block, 1, box)
        for feature in ("OsmSchema-V0.6", "DenseNodes"):
            _bytes_field(block, 4, feature.encode("ascii"))
        _bytes_field(block, 5, b"Sort.Type_then_ID")
        _bytes_field(block, 16, WRITING_PROGRAM.encode("ascii"))
        self._blob("OSMHeader", block)

    def _primitive_block(self, strings, group):
        block = bytearray()
        _bytes_field(block, 1, strings.encode())
        _bytes_field(block, 2, group)
        self._blob("OSMData", block)

    def write_nodes(self, nodes):
        for start in range(0, len(nodes), BLOCK_SIZE):
            chunk = nodes[start : start + BLOCK_SIZE]
            strings = _StringTable()
            ids, lats, lngs, keys_vals = [], [], [], []
            any_tags = False
            for node_id, lat, lng, tags in chunk:
                ids.append(node_id)
                lats.append(_coord(lat))
                lngs.append(_coord(lng))
                if tags:
                    any_tags = True
                    for key, value in sorted(tags.items()):
                        keys_vals.append(strings(key))
                        keys_vals.append(strings(value))
                keys_vals.append(0)
            dense = bytearray()
            _packed(dense, 1, ids, signed_delta=True)
            _packed(dense, 8, lats, signed_delta=True)
            _packed(dense, 9, lngs, signed_delta=True)
            if any_tags:
                _packed(dense, 10, keys_vals)
            group = bytearray()
            _bytes_field(group, 2, dense)
            self._primitive_block(strings, group)

    def write_ways(self, ways):
        for start in range(0, len(ways), BLOCK_SIZE):
            strings = _StringTable()
            group = bytearray()
            for way_id, tags, refs in ways[start : start + BLOCK_SIZE]:
                way = bytearray()
                _varint_field(way, 1, way_id)
                items = sorted(tags.items())
                _packed(way, 2, [strings(k) for k, _ in items])
                _packed(way, 3, [strings(v) for _, v in items])
                _packed(way, 8, refs, signed_delta=True)
                _bytes_field(group, 3, way)
            self._primitive_block(strings, group)

    def write_relations(self, relations):
        for start in range(0, len(relations), BLOCK_SIZE):
            strings = _StringTable()
            group = bytearray()
            for relation_id, tags, members in relations[start : start + BLOCK_SIZE]:
                relation = bytearray()
                _varint_field(relation, 1, relation_id)
                items = sorted(tags.items())
                _packed(relation, 2, [strings(k) for k, _ in items])
                _packed(relation, 3, [strings(v) for _, v in items])
                _packed(relation, 8, [strings(role) for _, _, role in members])
                _packed(relation, 9, [ref for _, ref, _ in members], signed_delta=True)
                _packed(relation, 10, [MEMBER_TYPES.index(kind) for kind, _, _ in members])
                _bytes_field(group, 4, relation)
            self._primitive_block(strings, group)


def write_pbf(path, nodes, ways, relations=(), bbox=None):
    """Writes a whole file; every list must be sorted by id."""
    with PbfWriter(path) as writer:
        writer.write_header(bbox)
        writer.write_nodes(list(nodes))
        writer.write_ways(list(ways))
        writer.write_relations(list(relations))


# -- decoding ----------------------------------------------------------------


def _read_varint(data, pos):
    result = 0
    shift = 0
    while True:
        byte = data[pos]
        pos += 1
        result |= (byte & 0x7F) << shift
        if byte < 0x80:
            return result, pos
        shift += 7


def _fields(data):
    """Yields ``(field, wire, value)``; length-delimited values are
    memoryviews, varints ints."""
    pos = 0
    end = len(data)
    while pos < end:
        key, pos = _read_varint(data, pos)
        field, wire = key >> 3, key & 7
        if wire == 0:
            value, pos = _read_varint(data, pos)
        elif wire == 2:
            length, pos = _read_varint(data, pos)
            value = data[pos : pos + length]
            pos += length
        elif wire == 1:
            value = data[pos : pos + 8]
            pos += 8
        elif wire == 5:
            value = data[pos : pos + 4]
            pos += 4
        else:
            raise ValueError("unsupported protobuf wire type {}".format(wire))
        yield field, wire, value


def _unpack(data):
    values = []
    pos = 0
    end = len(data)
    while pos < end:
        value, pos = _read_varint(data, pos)
        values.append(value)
    return values


def _unzigzag(value):
    return (value >> 1) ^ -(value & 1)


def _signed(value):
    return value - (1 << 64) if value >= 1 << 63 else value


def _blobs(path):
    """Yields ``(type, payload)`` for every block of a PBF file."""
    with open(path, "rb") as handle:
        while True:
            head = handle.read(4)
            if not head:
                return
            if len(head) < 4:
                raise ValueError("truncated PBF block header")
            (length,) = struct.unpack(">I", head)
            kind = None
            size = 0
            for field, _, value in _fields(memoryview(handle.read(length))):
                if field == 1:
                    kind = bytes(value).decode("ascii")
                elif field == 3:
                    size = value
            yield kind, handle.read(size)


def _blob_payload(blob):
    raw = None
    for field, _, value in _fields(memoryview(blob)):
        if field == 1:
            raw = bytes(value)
        elif field == 3:
            raw = zlib.decompress(value)
        elif field in (4, 5, 6, 7):
            raise ValueError("PBF blocks compressed other than with zlib are not supported")
    return raw if raw is not None else b""


def read_relations(path, keep=None):
    """The relations of a PBF as ``(id, tags, [(type, ref, role)])``, those for
    which ``keep(tags)`` is true (all without ``keep``).

    A block whose first group holds nodes or ways is skipped without decoding
    the rest of it: writers put one kind of object in a block.
    """
    relations = []
    for kind, blob in _blobs(path):
        if kind != "OSMData":
            continue
        payload = memoryview(_blob_payload(blob))
        groups = []
        strings = None
        for field, _, value in _fields(payload):
            if field == 1:
                strings = [bytes(s).decode("utf-8") for f, _, s in _fields(value) if f == 1]
            elif field == 2:
                groups.append(value)
        for group in groups:
            for field, _, value in _fields(group):
                if field != 4:
                    break
                relation = _decode_relation(value, strings)
                if keep is None or keep(relation[1]):
                    relations.append(relation)
    return relations


def _decode_relation(data, strings):
    relation_id = 0
    keys = vals = roles = memids = types = ()
    for field, wire, value in _fields(data):
        if field == 1:
            relation_id = _signed(value)
        elif field == 2:
            keys = _unpack(value) if wire == 2 else [value]
        elif field == 3:
            vals = _unpack(value) if wire == 2 else [value]
        elif field == 8:
            roles = _unpack(value) if wire == 2 else [value]
        elif field == 9:
            memids = _unpack(value) if wire == 2 else [value]
        elif field == 10:
            types = _unpack(value) if wire == 2 else [value]
    tags = {strings[k]: strings[v] for k, v in zip(keys, vals)}
    members = []
    ref = 0
    for role, delta, kind in zip(roles, memids, types):
        ref += _unzigzag(delta)
        members.append((MEMBER_TYPES[kind], ref, strings[role]))
    return relation_id, tags, members


def _dense_of(payload):
    """The DenseNodes message of a block's first group, else None."""
    for field, _, value in _fields(payload):
        if field == 2:
            for group_field, _, group_value in _fields(value):
                return group_value if group_field == 2 else None
    return None


def _first_id(dense):
    for field, _, value in _fields(dense):
        if field == 1:
            first, _ = _read_varint(value, 0)
            return _unzigzag(first)
    return None


def read_node_locations(path, ids):
    """``{id: (lat, lng)}`` for the given node ids of a PBF sorted by type then
    id. Only the node blocks whose id range holds a wanted id are decoded;
    reading stops at the first block of ways."""
    wanted = sorted(set(ids))
    found = {}
    if not wanted:
        return found
    previous = None  # (first id, payload) of the last node block

    def decode(payload, low, high):
        if any(low <= node_id < high for node_id in wanted):
            nodes = {}
            strings = []
            for field, _, value in _fields(payload):
                if field == 1:
                    strings = [bytes(s).decode("utf-8") for f, _, s in _fields(value) if f == 1]
            _decode_dense(_dense_of(payload), strings, nodes)
            for node_id in wanted:
                if node_id in nodes:
                    lat, lng, _ = nodes[node_id]
                    found[node_id] = (lat, lng)

    for kind, blob in _blobs(path):
        if kind != "OSMData":
            continue
        payload = memoryview(_blob_payload(blob))
        dense = _dense_of(payload)
        if dense is None:
            break
        first = _first_id(dense)
        if previous is not None:
            decode(previous[1], previous[0], first)
        previous = (first, payload)
        if len(found) == len(wanted):
            return found
    if previous is not None:
        decode(previous[1], previous[0], float("inf"))
    return found


def read_objects(path):
    """Every node, way and relation of a small PBF, for tests and checks:
    ``{"nodes": {id: (lat, lng, tags)}, "ways": {id: (tags, refs)},
    "relations": {id: (tags, members)}}``. Slow on anything large."""
    nodes, ways, relations = {}, {}, {}
    for kind, blob in _blobs(path):
        if kind != "OSMData":
            continue
        payload = memoryview(_blob_payload(blob))
        strings = []
        groups = []
        for field, _, value in _fields(payload):
            if field == 1:
                strings = [bytes(s).decode("utf-8") for f, _, s in _fields(value) if f == 1]
            elif field == 2:
                groups.append(value)
        for group in groups:
            for field, _, value in _fields(group):
                if field == 2:
                    _decode_dense(value, strings, nodes)
                elif field == 3:
                    way_id = 0
                    keys = vals = refs = ()
                    for f, _, v in _fields(value):
                        if f == 1:
                            way_id = _signed(v)
                        elif f == 2:
                            keys = _unpack(v)
                        elif f == 3:
                            vals = _unpack(v)
                        elif f == 8:
                            refs = _unpack(v)
                    ids, last = [], 0
                    for delta in refs:
                        last += _unzigzag(delta)
                        ids.append(last)
                    ways[way_id] = ({strings[k]: strings[v] for k, v in zip(keys, vals)}, ids)
                elif field == 4:
                    relation_id, tags, members = _decode_relation(value, strings)
                    relations[relation_id] = (tags, members)
    return {"nodes": nodes, "ways": ways, "relations": relations}


def _decode_dense(data, strings, nodes):
    ids = lats = lngs = keys_vals = ()
    for field, _, value in _fields(data):
        if field == 1:
            ids = _unpack(value)
        elif field == 8:
            lats = _unpack(value)
        elif field == 9:
            lngs = _unpack(value)
        elif field == 10:
            keys_vals = _unpack(value)
    node_id = lat = lng = 0
    kv = 0
    for index in range(len(ids)):
        node_id += _unzigzag(ids[index])
        lat += _unzigzag(lats[index])
        lng += _unzigzag(lngs[index])
        tags = {}
        if keys_vals:
            while keys_vals[kv] != 0:
                tags[strings[keys_vals[kv]]] = strings[keys_vals[kv + 1]]
                kv += 2
            kv += 1
        nodes[node_id] = (lat / 1e7, lng / 1e7, tags)
