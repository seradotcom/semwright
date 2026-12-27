"""Real-Blender oracle for mesh.audit, mesh.geometry.read and object.distance.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/inspection_oracle.py
(or with any Python that can `import bpy`).

Every shape has an answer that is known without the driver. Distances between shapes in random
places are compared with a dense search over both surfaces.
"""
import importlib.util
import math
import random
import sys
import tempfile
import time
import types
from pathlib import Path

import bpy
from mathutils import Vector

SOURCE = Path(__file__).resolve().parents[1] / "src"
package = types.ModuleType("semwright_blender_runtime")
package.__path__ = [str(SOURCE)]
sys.modules["semwright_blender_runtime"] = package


def load(name):
    spec = importlib.util.spec_from_file_location(f"semwright_blender_runtime.{name}", SOURCE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


semantic = load("semantic")
inspection = load("inspection")
store = semantic.SemanticStore(bpy, Path(tempfile.mkdtemp(prefix="semwright-inspection-")).resolve(strict=True))
look = inspection.GeometryInspection(bpy, store)
D = bpy.data

CORNERS = [(x, y, z) for x in (-1, 1) for y in (-1, 1) for z in (-1, 1)]
SIDES = [(0, 1, 3, 2), (4, 6, 7, 5), (0, 4, 5, 1), (2, 3, 7, 6), (0, 2, 6, 4), (1, 5, 7, 3)]


def mesh(name, vertices, faces, edges=()):
    data = D.meshes.new(name)
    data.from_pydata(vertices, list(edges), faces)
    store.changed()
    return data


def place(name, data, location=(0, 0, 0), rotation=(0, 0, 0), scale=(1, 1, 1)):
    item = D.objects.new(name, data)
    item.location, item.rotation_euler, item.scale = location, rotation, scale
    bpy.context.scene.collection.objects.link(item)
    store.changed()
    return item


def box(name, size, location=(0, 0, 0), rotation=(0, 0, 0)):
    data = mesh(name, [tuple(c * s / 2 for c, s in zip(corner, size)) for corner in CORNERS], SIDES)
    return place(name, data, location, rotation)


def audit(data, **options):
    result = look.mesh_audit(store._ref("meshes", data.name), **options)
    return result, {item["code"]: item for item in result["findings"]}


def distance(a, b, **options):
    return look.object_distance(store._ref("objects", a.name), store._ref("objects", b.name), **options)


def refused(code, call, *args, **options):
    try:
        call(*args, **options)
    except semantic.SemanticError as error:
        assert error.code == code, (error.code, str(error))
        return
    raise AssertionError(f"expected {code}")


def test_audit():
    result, found = audit(mesh("Cube", CORNERS, SIDES))
    assert not found and result["closed"] and result["pieces"] == 1 and result["triangles"] == 12, result

    result, found = audit(mesh("Inward", CORNERS, [tuple(reversed(side)) for side in SIDES]))
    assert set(found) == {"faces_look_inward"} and found["faces_look_inward"]["count"] == 6, found

    result, found = audit(mesh("Open", CORNERS, SIDES[1:]))
    assert set(found) == {"open_edges"} and found["open_edges"]["count"] == 4 and not result["closed"], found

    result, found = audit(mesh("Turned", CORNERS, [tuple(reversed(SIDES[0]))] + SIDES[1:]))
    assert set(found) == {"faces_turned_against_each_other"}, found
    assert found["faces_turned_against_each_other"]["count"] == 4, found

    fan = mesh("Fan", [(0, 0, 0), (0, 0, 1), (1, 0, 0), (-1, 1, 0), (-1, -1, 0)], [(0, 1, 2), (0, 1, 3), (0, 1, 4)])
    assert audit(fan)[1]["too_many_faces_on_edge"]["count"] == 1

    loose = mesh("Loose", [(0, 0, 0), (1, 0, 0), (0, 1, 0), (5, 5, 5), (6, 6, 6), (9, 9, 9)], [(0, 1, 2)], [(3, 4)])
    result, found = audit(loose)
    assert found["edges_without_faces"]["count"] == 1 and found["loose_vertices"]["first"] == [5], found
    assert result["pieces"] == 3, result

    pinned = mesh("Pinned", CORNERS + [(5, 5, 5)], SIDES, [(0, 8)])
    result, found = audit(pinned)
    assert result["closed"] and set(found) == {"edges_without_faces"}, (result, found)

    strip = mesh("Strip", [(0, 0, 0), (1, 0, 0), (2, 0, 0), (0, 0, 0.00005), (0, 1, 0), (2, 1, 0.3), (2, 0, 0)],
                 [(0, 1, 2), (3, 4, 5, 6), (6, 5, 4, 3)])
    result, found = audit(strip)
    assert found["narrow_faces"]["first"] == [0], found
    assert found["repeated_faces"]["first"] == [2], found
    assert found["vertices_in_the_same_place"]["first"] == [0, 2, 3, 6], found
    assert found["bent_faces"]["count"] == 2, found
    assert "vertices_in_the_same_place" in audit(strip, tolerance=1e-6)[1]
    assert audit(strip, tolerance=1e-6)[1]["vertices_in_the_same_place"]["first"] == [2, 6]

    broken = mesh("Broken", [(0, 0, 0), (1, 0, 0), (float("nan"), 1, 0)], [(0, 1, 2)])
    assert audit(broken)[1]["broken_coordinates"]["first"] == [2]
    assert audit(mesh("Nothing", [], []))[0]["findings"] == []
    refused("InvalidArgument", audit, broken, tolerance=0.0)
    refused("InvalidArgument", audit, broken, tolerance=float("nan"))


def test_uv():
    data = mesh("Sheet", [(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)], [(0, 1, 2, 3)])
    for name, corners in {
        "Even": [(0, 0), (1, 0), (1, 1), (0, 1)],
        "Long": [(0, 0), (8, 0), (8, 1), (0, 1)],
        "Flat": [(0.5, 0.5)] * 4,
        "Broken": [(0, 0), (float("inf"), 0), (1, 1), (0, 1)],
    }.items():
        layer = data.uv_layers.new(name=name)
        # Setting one value at a time would clamp the broken one.
        layer.data.foreach_set("uv", [axis for corner in corners for axis in corner])
    store.changed()
    layers = {layer["name"]: layer for layer in audit(data)[0]["uv_layers"]}
    assert math.isclose(layers["Even"]["worst_stretch"], 1.0, rel_tol=1e-5) and not layers["Even"]["stretched_triangles"]
    assert math.isclose(layers["Long"]["worst_stretch"], 8.0, rel_tol=1e-5) and layers["Long"]["stretched_triangles"] == 2
    assert layers["Long"]["corners_outside_the_unit_square"] == 2
    assert layers["Flat"]["faces_without_area"] == 1 and layers["Flat"]["worst_stretch"] is None
    assert layers["Broken"]["broken_corners"] == 1


def test_read():
    data = mesh("Grid", [(x * 0.5, y * 0.25, 0) for y in range(40) for x in range(40)],
                [(y * 40 + x, y * 40 + x + 1, y * 40 + x + 41, y * 40 + x + 40) for y in range(39) for x in range(39)])
    ref = store._ref("meshes", data.name)
    read = {}
    for domain in ("vertices", "edges", "faces"):
        items, offset = [], 0
        while offset is not None:
            page = look.mesh_geometry_read(ref, domain, offset, 700)
            assert page["offset"] == offset and page["items"]
            items += page["items"]
            offset = page["next_offset"]
        assert page["total"] == len(items)
        read[domain] = items
    assert read["vertices"] == [list(v.co) for v in data.vertices]
    copy = D.meshes.new("Copy")
    store.changed()
    store.mesh_geometry_initialize(store._ref("meshes", "Copy"), read["vertices"], read["edges"], read["faces"])
    assert [list(p.vertices) for p in copy.polygons] == read["faces"] and len(copy.edges) == len(data.edges)

    wheel = mesh("Wheel", [(math.cos(i / 750), math.sin(i / 750), z) for z in range(3) for i in range(3000)],
                 [tuple(range(k * 3000, (k + 1) * 3000)) for k in range(3)])
    ref = store._ref("meshes", wheel.name)
    page = look.mesh_geometry_read(ref, "faces")
    assert len(page["items"]) == 2 and page["next_offset"] == 2, page["next_offset"]
    assert look.mesh_geometry_read(ref, "faces", 3)["items"] == []
    refused("InvalidArgument", look.mesh_geometry_read, ref, "faces", 0, 1001)
    refused("InvalidArgument", look.mesh_geometry_read, ref, "loops")


def test_relations():
    base = box("Base", (2, 2, 2))
    for name, size, location, rotation, relation, gap in [
        ("Above", (1, 1, 1), (0, 0, 2), (0, 0, 0), "apart", 0.5),
        ("On top", (1, 1, 1), (0, 0, 1.5), (0, 0, 0), "touching", 0.0),
        ("Same size on top", (2, 2, 2), (0, 0, 2), (0, 0, 0), "touching", 0.0),
        ("Over the border", (1, 1, 1), (1, 0.3, 1.5), (0, 0, 0), "touching", 0.0),
        ("Turned on top", (1, 1, 1), (0.9, 0, 1.5), (0, 0, 0.6), "touching", 0.0),
        ("Shared edge", (2, 2, 2), (2, 0, 2), (0, 0, 0), "touching", 0.0),
        ("Shared corner", (2, 2, 2), (2, 2, 2), (0, 0, 0), "touching", 0.0),
        ("Sunk", (1, 1, 1), (0, 0, 1.4), (0, 0, 0), "crossing", 0.0),
        ("Pushed into a corner", (2, 2, 2), (1.9, 1.9, 1.9), (0, 0, 0), "crossing", 0.0),
        ("Rod through", (0.2, 0.2, 9), (0, 0, 0), (0, 0, 0), "crossing", 0.0),
        ("Plate through", (9, 9, 0.1), (0, 0, 0), (0, 0, 0), "crossing", 0.0),
        ("Held", (0.5, 0.5, 0.5), (0.1, 0, 0), (0.3, 0.2, 0.1), "inside", None),
    ]:
        other = box(name, size, location, rotation)
        for first, second, held in ((base, other, "b_in_a"), (other, base, "a_in_b")):
            result = distance(first, second)
            assert result["relation"] == relation and result["settled"], (name, result)
            assert gap is None or abs(result["distance"] - gap) < 1e-5, (name, result)
            assert result["inside"] == (held if relation == "inside" else None), (name, result)
            assert result["inside_checked"], (name, result)
    held = distance(base, D.objects["Held"])
    assert 0.3 < held["distance"] < 0.65, held
    near = box("Near", (1, 1, 1), (0, 0, 1.50005))
    assert distance(base, near)["relation"] == "touching"
    assert distance(base, near, tolerance=1e-5)["relation"] == "apart"

    # Two edges that pass each other: no corner is near a face.
    one = box("Roof", (4, 1, 1), (0, 0, 10), (math.pi / 4, 0, 0))
    two = box("Beam", (1, 4, 1), (0, 0, 10 + math.sqrt(2) + 0.25), (0, math.pi / 4, 0))
    result = distance(one, two)
    assert result["relation"] == "apart" and abs(result["distance"] - 0.25) < 1e-5, result
    assert abs((Vector(result["point_a"]) - Vector(result["point_b"])).length - 0.25) < 1e-5, result
    assert abs(result["point_a"][2] - 10 - math.sqrt(0.5)) < 1e-5, result

    # An open bowl has no inside, so a ball over its floor is only apart.
    bowl = place("Bowl", mesh("Bowl", CORNERS, SIDES[:5]), (50, 0, 0))
    ball = box("Ball", (0.5, 0.5, 0.5), (50, 0, 0))
    assert distance(ball, bowl)["relation"] == "apart"


def test_aligned_boxes():
    """Boxes on a coarse lattice, where flush sides are common and the answer is simple arithmetic."""
    draw = random.Random(11)
    seen = {}
    for round_ in range(160):
        spans = [[sorted(draw.sample(range(5), 2)) for _ in range(3)] for _ in range(2)]
        a, b = (box(f"{name}{round_}", [high - low for low, high in span],
                    [(low + high) / 2 + shift for (low, high), shift in zip(span, (0, -300, 0))])
                for name, span in zip(("First", "Second"), spans))
        overlap = [min(p[1], q[1]) - max(p[0], q[0]) for p, q in zip(*spans)]
        a_in_b = all(q[0] <= p[0] and p[1] <= q[1] for p, q in zip(*spans))
        b_in_a = all(p[0] <= q[0] and q[1] <= p[1] for p, q in zip(*spans))
        if min(overlap) < 0:
            expected = "apart"
        elif min(overlap) == 0:
            expected = "touching"
        else:
            expected = "inside" if a_in_b != b_in_a else "crossing"
        result = distance(a, b)
        assert result["relation"] == expected and result["settled"], (spans, expected, result)
        if expected == "inside":
            assert result["inside"] == ("a_in_b" if a_in_b else "b_in_a"), (spans, result)
        gap = math.sqrt(sum(min(0, value) ** 2 for value in overlap))
        assert expected == "inside" or abs(result["distance"] - gap) < 1e-4, (spans, gap, result)
        seen[expected] = seen.get(expected, 0) + 1
    assert len(seen) == 4 and min(seen.values()) >= 5, seen


def test_open_surfaces():
    sheet = place("Floor", mesh("Floor", [(-2, -2, 0), (2, -2, 0), (2, 2, 0), (-2, 2, 0)], [(0, 1, 2, 3)]), (0, 500, 0))
    for name, size, location, relation in [
        ("Standing", (1, 1, 1), (0, 500, 0.5), "touching"),
        ("Through the floor", (1, 1, 1), (0, 500, 0), "crossing"),
        ("Beside the floor", (1, 1, 1), (2.5, 500, 0), "touching"),
        ("Through its border", (1, 1, 1), (1.5, 500, 0), "crossing"),
        ("Around the floor", (9, 9, 3), (0, 500, 0), "inside"),
    ]:
        result = distance(sheet, box(name, size, location))
        assert result["relation"] == relation and result["settled"], (name, result)


def test_scene_state():
    """Parents and scale count, what is not worked out is refused, and asking changes nothing."""
    source = mesh("Unit", CORNERS, SIDES)
    parent = place("Parent", None, (100, 0, 0), scale=(2, 2, 2))
    child = place("Child", source)
    child.parent = parent
    row = place("Row", source, (100, 0, 5))
    store.changed()
    before = (len(D.meshes), len(D.objects), store.generation, child.matrix_basis.copy())
    # The unit reaches 1 from its middle, and the parent makes the child twice as large.
    def between(**options):
        return {key: value for key, value in distance(child, row, **options).items() if not key.endswith("_ref")}

    result = between()
    assert abs(result["distance"] - 2.0) < 1e-5, result
    assert (len(D.meshes), len(D.objects), store.generation) == before[:3] and child.matrix_basis == before[3]

    # The place agrees with Blender's own, also with offsets, other rotations and several parents.
    chain = None
    for i, mode in enumerate(("XYZ", "QUATERNION", "AXIS_ANGLE", "ZXY")):
        link = place(f"Link{i}", source, (i + 1, 0.3, -i), scale=(1, 1.5, 0.5 + i))
        link.rotation_mode = mode
        link.rotation_euler, link.rotation_quaternion = (0.1, i, 2), (0.7, 0.1 * i, 0.5, 0.2)
        link.rotation_axis_angle = (1.1, 0.2, 0.4, 0.8)
        link.delta_location, link.delta_scale = (0, i, 0.5), (1, 1.2, 1)
        link.delta_rotation_euler, link.delta_rotation_quaternion = (0, 0.4, 0), (0.9, 0, 0.3, 0)
        if chain is not None:
            link.parent, link.matrix_parent_inverse = chain, chain.matrix_basis.inverted()
        chain = link
    bpy.context.view_layer.update()
    for i in range(4):
        link = D.objects[f"Link{i}"]
        ours = inspection._placement(link)
        assert all(abs(x - y) < 1e-4 for one, two in zip(ours, link.matrix_world) for x, y in zip(one, two)), link.name

    array = row.modifiers.new("Array", "ARRAY")
    refused("Unsupported", distance, child, row)
    assert between(base_shape=True) == result
    array.show_viewport = False
    assert between() == result
    row.constraints.new("COPY_LOCATION")
    refused("Unsupported", distance, child, row, base_shape=True)
    row.constraints[0].mute = True
    assert between() == result
    parent.keyframe_insert("location", frame=1)
    refused("Unsupported", distance, child, row)
    parent.animation_data_clear()
    parent.driver_add("location", 0)
    refused("Unsupported", distance, child, row)
    parent.driver_remove("location", 0)
    parent.animation_data_clear()
    link = D.objects["Link1"]
    link.parent_type, link.parent_vertices = "VERTEX", (0, 0, 0)
    refused("Unsupported", distance, link, row)

    lamp = place("Lamp", D.lights.new("Lamp", "POINT"))
    store.changed()
    refused("InvalidArgument", distance, child, lamp)
    refused("InvalidArgument", distance, child, child)
    refused("InvalidArgument", distance, child, row, base_shape=1)
    empty = place("Empty mesh", mesh("Empty mesh", [], []))
    refused("Unsupported", distance, child, empty)
    bent = place("Bent", source.copy())
    bent.shape_key_add(name="Basis")
    refused("Unsupported", distance, child, bent)
    assert distance(child, bent, base_shape=True)["distance"] > 90


def test_random_distances():
    """Never more than what a dense search finds, and never less than the claimed lower bound."""
    draw = random.Random(7)
    source = mesh("Gem", [(0, 0, 1), (0.9, 0, 0), (0, 0.7, 0), (-0.8, 0, 0), (0, -0.6, 0), (0, 0, -1.2)],
                  [(0, 1, 2), (0, 2, 3), (0, 3, 4), (0, 4, 1), (5, 2, 1), (5, 3, 2), (5, 4, 3), (5, 1, 4)])

    def samples(item, steps=24):
        matrix = item.matrix_basis
        points = []
        for face in item.data.polygons:
            a, b, c = (matrix @ item.data.vertices[i].co for i in face.vertices)
            points += [a + (b - a) * (i / steps) + (c - a) * (j / steps) for i in range(steps + 1) for j in range(steps + 1 - i)]
        return points

    for round_ in range(25):
        a = place(f"A{round_}", source, (0, 200, 0), [draw.uniform(0, 6) for _ in range(3)])
        towards = Vector([draw.uniform(-1, 1) for _ in range(3)]).normalized() * draw.uniform(2.1, 4)
        b = place(f"B{round_}", source, Vector((0, 200, 0)) + towards, [draw.uniform(0, 6) for _ in range(3)])
        result = distance(a, b)
        tree = inspection.KDTree(len(samples(b)))
        for i, point in enumerate(samples(b)):
            tree.insert(point, i)
        tree.balance()
        dense = min(tree.find(point)[2] for point in samples(a))
        assert result["relation"] == "apart" and result["distance"] == result["distance_at_least"], result
        assert result["distance"] <= dense + 1e-4 and dense - result["distance"] < 0.12, (result, dense)


def test_limits():
    """Two large flat sheets far apart: the work limit is reached and the answer stays true."""
    size = 60
    grid = mesh("Sheets", [(x / size, y / size, 0) for y in range(size + 1) for x in range(size + 1)],
                [(y * (size + 1) + x, y * (size + 1) + x + 1, (y + 1) * (size + 1) + x + 1, (y + 1) * (size + 1) + x)
                 for y in range(size) for x in range(size)])
    low, high = place("Low", grid, (0, 0, 300)), place("High", grid, (0.003, 0.004, 301))
    result = distance(low, high)
    assert result["relation"] == "apart" and result["settled"], result
    assert result["distance_at_least"] <= 1.0 + 1e-5 and abs(result["distance"] - 1.0) < 1e-4, result
    limit, inspection.MAX_EDGE_TESTS = inspection.MAX_EDGE_TESTS, 1
    try:
        close = distance(D.objects["Roof"], D.objects["Beam"], tolerance=0.249)
        assert close["distance_at_least"] <= 0.25 + 1e-5 <= close["distance"] + 2e-5, close
        assert close["relation"] in {"apart", "unknown"} and close["settled"] == (close["relation"] != "unknown"), close
    finally:
        inspection.MAX_EDGE_TESTS = limit


def test_heavy():
    """What an agent can build to hurt the others: Blender keeps its time and its memory."""
    source = mesh("Heavy unit", CORNERS, SIDES)
    one, two = place("Heavy one", source, (0, 0, 500)), place("Heavy two", source, (3, 0, 500))
    # Far too much for any Blender once it is worked out, so no question may work it out.
    for level in range(3):
        bomb = place(f"Bomb{level}", source, (0, 0, 600)).modifiers.new("Bomb", "SUBSURF")
        bomb.levels = 11
    started = time.monotonic()
    assert abs(distance(one, two)["distance"] - 1.0) < 1e-5
    refused("Unsupported", distance, one, D.objects["Bomb0"])
    assert abs(distance(one, D.objects["Bomb0"], base_shape=True)["distance"] - 98.0) < 1e-3
    assert audit(source)[0]["closed"] and time.monotonic() - started < 5

    # Everything in the same place: 40,000 triangles that all meet all of the other 40,000.
    count = 40_000
    pile = mesh("Pile", [(0, 0, 0), (1, 0, 0), (0, 1, 0)] * count, [(3 * i, 3 * i + 1, 3 * i + 2) for i in range(count)])
    for shift in (0.0, 0.1, 0.5):
        started = time.monotonic()
        pair = place(f"Pile a{shift}", pile, (0, 0, 700)), place(f"Pile b{shift}", pile, (shift, 0, 700 + shift))
        try:
            answer = distance(*pair)
            assert answer["relation"] != "apart" or shift == 0.5, answer
        except semantic.SemanticError as error:
            assert error.code == "ResourceExhausted", error
        print(f"  piles {shift} apart: {time.monotonic() - started:.1f} s")
        assert time.monotonic() - started < 30
    for tolerance in (0.0001, 1000):
        started = time.monotonic()
        found = audit(pile, tolerance=tolerance)[1]
        assert found["vertices_in_the_same_place"]["count"] == 3 * count, found
        assert time.monotonic() - started < 20, time.monotonic() - started


def test_broken():
    """A mesh whose faces point outside its own data, as a damaged file can bring it."""
    good = place("Good", mesh("Good", CORNERS, SIDES), (0, 0, 800))
    for collection, name, value in (("loops", "vertex_index", 2_000_000_000), ("loops", "vertex_index", -1),
                                    ("loops", "edge_index", 2_000_000_000), ("polygons", "loop_start", 2_000_000_000)):
        data = mesh("Damaged", CORNERS, SIDES)
        setattr(getattr(data, collection)[0], name, value)
        item = place("Damaged", data, (5, 0, 800))
        store.changed()
        refused("InvalidArgument", lambda: audit(data))
        if name != "edge_index":  # Distance does not use it.
            refused("InvalidArgument", distance, good, item)
        if collection == "polygons":
            refused("InvalidArgument", look.mesh_geometry_read, store._ref("meshes", data.name), "faces")
        D.objects.remove(item)
        D.meshes.remove(data)


test_audit()
test_uv()
test_read()
test_relations()
test_aligned_boxes()
test_open_surfaces()
test_scene_state()
test_random_distances()
test_limits()
test_heavy()
test_broken()
print(f"inspection oracle passed on Blender {bpy.app.version_string}")
