"""The OSM PBF writer and the road network builder, without QGIS."""

import pytest

from wayfarer_routing import osm_pbf, road_network
from wayfarer_routing.road_network import RoadNetwork, node_key, parse_hstore

ROAD = {"highway": "residential"}


def written(network, tmp_path):
    nodes, ways, relations, bbox = network.build()
    path = str(tmp_path / "roads.osm.pbf")
    osm_pbf.write_pbf(path, nodes, ways, relations, bbox)
    return osm_pbf.read_objects(path)


def coords_of(objects, way_id):
    _, refs = objects["ways"][way_id]
    return [(objects["nodes"][ref][1], objects["nodes"][ref][0]) for ref in refs]


def test_parse_hstore():
    assert parse_hstore('"maxspeed"=>"50","oneway"=>"yes"') == {"maxspeed": "50", "oneway": "yes"}
    assert parse_hstore('"name:en"=>"The \\"Quay\\"", "note"=>"a\\\\b"') == {
        "name:en": 'The "Quay"',
        "note": "a\\b",
    }
    assert parse_hstore('"a"=>NULL,"b"=>"x"') == {"b": "x"}
    assert parse_hstore("") == {}
    assert parse_hstore(None) == {}
    # A broken tail keeps what came before it.
    assert parse_hstore('"a"=>"1","b"=>') == {"a": "1"}


def test_pbf_round_trip(tmp_path):
    path = str(tmp_path / "t.osm.pbf")
    nodes = [(1, 43.7, 7.4, None), (2, 43.7001, 7.4002, {"barrier": "gate"}), (9, -12.5, -0.25, None)]
    ways = [(5, {"highway": "primary", "name": "Żółta"}, [1, 2, 9])]
    members = [("way", 5, "from"), ("node", 2, "via"), ("way", 5, "to")]
    relations = [(3, {"type": "restriction", "restriction": "no_left_turn"}, members)]
    osm_pbf.write_pbf(path, nodes, ways, relations, (-0.25, -12.5, 7.4002, 43.7001))
    objects = osm_pbf.read_objects(path)
    assert objects["nodes"][1][:2] == (43.7, 7.4)
    assert objects["nodes"][2][2] == {"barrier": "gate"}
    assert objects["nodes"][9][:2] == (-12.5, -0.25)
    assert objects["ways"][5] == ({"highway": "primary", "name": "Żółta"}, [1, 2, 9])
    assert objects["relations"][3][1] == [("way", 5, "from"), ("node", 2, "via"), ("way", 5, "to")]
    assert osm_pbf.read_relations(path) == [(3, relations[0][1], relations[0][2])]
    assert osm_pbf.read_node_locations(path, [2, 9, 77]) == {2: (43.7001, 7.4002), 9: (-12.5, -0.25)}


def test_pbf_blocks_split(tmp_path):
    path = str(tmp_path / "big.osm.pbf")
    count = osm_pbf.BLOCK_SIZE * 2 + 5
    nodes = [(i, 50.0 + i * 1e-6, 19.0, None) for i in range(1, count + 1)]
    ways = [(1, ROAD, list(range(1, count + 1)))]
    osm_pbf.write_pbf(path, nodes, ways)
    objects = osm_pbf.read_objects(path)
    assert len(objects["nodes"]) == count
    assert osm_pbf.read_node_locations(path, [1, osm_pbf.BLOCK_SIZE + 1, count]) == {
        1: pytest.approx((50.000001, 19.0)),
        osm_pbf.BLOCK_SIZE + 1: pytest.approx((50.0 + (osm_pbf.BLOCK_SIZE + 1) * 1e-6, 19.0)),
        count: pytest.approx((50.0 + count * 1e-6, 19.0)),
    }


def test_shared_vertices_are_junctions(tmp_path):
    network = RoadNetwork(connect_ends_m=0)
    network.add_line([(19.0, 50.0), (19.001, 50.0)], ROAD, 10)
    network.add_line([(19.001, 50.0), (19.001, 50.001)], ROAD, 11)
    # Crosses the first line without a shared vertex: a bridge, not a junction.
    network.add_line([(19.0005, 49.9995), (19.0005, 50.0005)], dict(ROAD, bridge="yes"), 12)
    network.add_line([(19.0, 50.0), (19.0, 50.001)], {"waterway": "river"}, 13)
    objects = written(network, tmp_path)
    assert set(objects["ways"]) == {10, 11, 12}
    assert objects["ways"][10][1][-1] == objects["ways"][11][1][0]
    assert not set(objects["ways"][12][1]) & set(objects["ways"][10][1])
    assert network.report["linesNotRoads"] == 1
    assert len(objects["nodes"]) == 5


def test_loose_ends_join_vertex_or_segment(tmp_path):
    network = RoadNetwork(connect_ends_m=2.0)
    network.add_line([(19.0, 50.0), (19.002, 50.0)], ROAD, 10)
    # Ends 0.5 m north of the middle of line 10: a vertex is inserted there.
    network.add_line([(19.001, 50.001), (19.001, 50.0000045)], ROAD, None)
    # Ends 1 m from line 10's east end: joined to that vertex.
    network.add_line([(19.0021, 50.001), (19.00201, 50.000009)], ROAD, None)
    # A bridge end near the road stays apart, and so does an end 5 m away.
    network.add_line([(19.0015, 50.001), (19.0015, 50.000004)], dict(ROAD, bridge="yes"), None)
    network.add_line([(19.0005, 50.001), (19.0005, 50.000045)], ROAD, None)
    objects = written(network, tmp_path)
    assert network.report["endsConnected"] == 2
    main = coords_of(objects, 10)
    assert len(main) == 3
    assert main[1] == pytest.approx((19.001, 50.0))
    ways = sorted(w for w in objects["ways"] if w != 10)
    assert coords_of(objects, ways[0])[-1] == pytest.approx((19.001, 50.0))
    assert coords_of(objects, ways[1])[-1] == pytest.approx((19.002, 50.0))
    assert coords_of(objects, ways[2])[-1] == pytest.approx((19.0015, 50.000004))
    assert coords_of(objects, ways[3])[-1] == pytest.approx((19.0005, 50.000045))


def test_node_tags_land_on_vertices(tmp_path):
    network = RoadNetwork(connect_ends_m=0)
    network.add_line([(19.0, 50.0), (19.001, 50.0)], ROAD, 10)
    network.add_node_tags(19.001, 50.0, {"barrier": "gate"})
    network.add_node_tags(19.0, 50.000002, {"highway": "traffic_signals"}, tolerance_m=0.5)
    network.add_node_tags(19.0005, 50.0005, {"barrier": "bollard"})
    objects = written(network, tmp_path)
    refs = objects["ways"][10][1]
    assert objects["nodes"][refs[1]][2] == {"barrier": "gate"}
    assert objects["nodes"][refs[0]][2] == {"highway": "traffic_signals"}
    assert network.report["nodeTagsUnmatched"] == 1


def test_split_and_new_lines_get_their_own_ids(tmp_path):
    network = RoadNetwork(connect_ends_m=0)
    network.add_line([(19.0, 50.0), (19.001, 50.0)], ROAD, 500)
    network.add_line([(19.001, 50.0), (19.002, 50.0)], ROAD, 500)
    network.add_line([(19.002, 50.0), (19.003, 50.0)], ROAD, None)
    objects = written(network, tmp_path)
    assert sorted(objects["ways"]) == [500, 501, 502]
    assert network.report["idsRenumbered"] == 1


def restriction(rid, from_way, via_node, to_way, kind="no_left_turn"):
    return (
        rid,
        {"type": "restriction", "restriction": kind},
        [("way", from_way, "from"), ("node", via_node, "via"), ("way", to_way, "to")],
    )


def test_restrictions_follow_edits(tmp_path):
    network = RoadNetwork(connect_ends_m=0)
    # A cross: 1 and 2 west to east (split at the junction), 3 south to north.
    network.add_line([(19.0, 50.0), (19.001, 50.0)], ROAD, 1)
    network.add_line([(19.001, 50.0), (19.002, 50.0)], ROAD, 2)
    network.add_line([(19.001, 49.999), (19.001, 50.0), (19.001, 50.001)], ROAD, 3)
    # Way 1 was split in QGIS: both parts keep osm_id 4; only one meets 3.
    network.add_line([(19.0, 50.001), (19.0005, 50.001)], ROAD, 4)
    network.add_line([(19.0005, 50.001), (19.001, 50.001)], ROAD, 4)
    network.add_relations(
        [
            restriction(100, 1, 7001, 3),
            restriction(101, 4, 7002, 3, "no_right_turn"),
            restriction(102, 1, 7003, 99),  # way 99 was deleted
            restriction(103, 3, 7004, 3, "no_u_turn"),  # needs the node's location
            (104, {"type": "route", "route": "road", "ref": "A4"}, [("way", 1, ""), ("way", 2, ""), ("way", 99, "")]),
            (105, {"type": "multipolygon"}, [("way", 1, "outer")]),
        ]
    )
    assert network.unresolved_via_nodes() == [7004]
    network.add_node_locations({7004: (50.001, 19.001)})
    objects = written(network, tmp_path)
    relations = objects["relations"]
    assert sorted(relations) == [100, 101, 103, 104]
    junction = node_key(19.001, 50.0)
    (via_kind, via_ref, _) = relations[100][1][1]
    assert via_kind == "node" and objects["nodes"][via_ref][:2] == pytest.approx((junction[0] / 1e7, junction[1] / 1e7))
    # The split part that touches way 3 is the one that got the new id.
    from_way = relations[101][1][0][1]
    assert coords_of(objects, from_way)[-1] == pytest.approx((19.001, 50.001))
    u_turn_via = relations[103][1][1][1]
    assert objects["nodes"][u_turn_via][:2] == pytest.approx((50.001, 19.001))
    assert [m[1] for m in relations[104][1]] == [1, 2]
    assert network.report["relationsDropped"] == 1


def test_is_road():
    assert road_network.is_road({"highway": "track"})
    assert road_network.is_road({"route": "ferry"})
    assert not road_network.is_road({"route": "bus"})
    assert not road_network.is_road({"railway": "rail"})
