"""Read-only geometry checks for the Blender semantic driver.

Three questions that counts of vertices and faces cannot answer: what is wrong with a mesh, which
points and faces it has, and how two Objects sit next to each other. Nothing here writes to the file.
Nothing makes Blender work the scene out either: a scene can be too heavy for that, and then Blender
closes with the unsaved work in it. Work is bounded before it starts. A result that could not be
settled inside those bounds says so instead of guessing.
"""
import math
import time

from mathutils import Matrix, Vector
from mathutils.bvhtree import BVHTree
from mathutils.geometry import closest_point_on_tri
from mathutils.kdtree import KDTree

from .semantic import MAX_NAME, SemanticError, _finite, _text

MAX_AUDIT_VERTICES = 250_000
MAX_AUDIT_FACES = 250_000
MAX_AUDIT_LOOPS = 1_000_000
MAX_UV_LAYERS = 8
LISTED_ELEMENTS = 8
STRETCHED = 4.0

PAGE_ITEMS = 1000
PAGE_NUMBERS = 8000

MAX_DISTANCE_VERTICES = 250_000
MAX_DISTANCE_TRIANGLES = 500_000
MAX_EDGE_TESTS = 200_000
MAX_CROSSING_PAIRS = 50_000
MAX_CONTACT_PAIRS = 20_000
MAX_CONTACT_POINTS = 20_000
MAX_PIECES = 256
MAX_PARENTS = 64
# Two trees are compared in blocks of at most this many pairs of triangles, because Blender lists
# every pair that meets and has no limit of its own.
OVERLAP_BLOCK = 1_000_000
SECONDS = 10.0  # Everybody else who uses this Blender waits meanwhile.
# Directions without a relation to the axes, so that a ray rarely runs along an edge.
RAYS = tuple(Vector(ray).normalized() for ray in ((0.5377, 0.7312, 0.4193), (-0.6121, 0.3517, 0.7083), (0.2873, -0.8191, 0.4967)))


def _tolerance(value, minimum):
    if not _finite(value) or isinstance(value, bool) or not minimum <= float(value) <= 1000.0:
        raise SemanticError("InvalidArgument", "Tolerance is out of range")
    return float(value)


def _clock():
    """A check that ends the work once it took too long, and gives Blender back to the others."""
    until = time.monotonic() + SECONDS

    def check():
        if time.monotonic() > until:
            raise SemanticError("ResourceExhausted", "The geometry takes too long to work out")
    return check


def _read(collection, attribute, width, kind=int):
    values = [kind(0)] * (len(collection) * width)
    collection.foreach_get(attribute, values)
    return values


def _require_corners(mesh):
    """Refuse a mesh whose faces point outside its own data. Blender does not check that when it cuts
    faces into triangles or lists their corners, and closes."""
    loops, vertices = len(mesh.loops), len(mesh.vertices)
    starts, sizes = (_read(mesh.polygons, name, 1) for name in ("loop_start", "loop_total"))
    corners = _read(mesh.loops, "vertex_index", 1)
    if (any(not 0 <= index < vertices for index in corners)
            or any(start < 0 or size < 3 or start + size > loops for start, size in zip(starts, sizes))):
        raise SemanticError("InvalidArgument", "Mesh has faces or edges that point outside its own data")
    return starts, sizes, corners


class _Pieces:
    """Which vertices hang together through edges."""

    def __init__(self, count):
        self.parent = list(range(count))

    def find(self, item):
        parent = self.parent
        while parent[item] != item:
            parent[item] = parent[parent[item]]
            item = parent[item]
        return item

    def join(self, first, second):
        self.parent[self.find(second)] = self.find(first)


def _uv_stretch(points, uv):
    """How much longer a texture is drawn in one direction than in the other; None without an answer."""
    first, second = points[1] - points[0], points[2] - points[0]
    (u1, v1), (u2, v2) = ((uv[i][0] - uv[0][0], uv[i][1] - uv[0][1]) for i in (1, 2))
    if u1 * v2 - u2 * v1 == 0.0:
        return None
    along_u, along_v = first * v2 - second * v1, second * u1 - first * u2
    uu, vv, uv_dot = along_u.dot(along_u), along_v.dot(along_v), along_u.dot(along_v)
    area = along_u.cross(along_v).length
    if area <= 1e-12 * max(uu, vv):
        return None
    return (uu + vv + math.hypot(uu - vv, 2.0 * uv_dot)) * 0.5 / area


def _placement(item, depth=0):
    """Where an Object is, from its own numbers and those of its parents."""
    label = _text(item.name, MAX_NAME)
    moved = item.animation_data
    if any(not constraint.mute for constraint in item.constraints):
        raise SemanticError("Unsupported", f"{label} is placed by a constraint, which is not worked out here")
    if moved is not None and (moved.action is not None or len(moved.nla_tracks) or len(moved.drivers)):
        raise SemanticError("Unsupported", f"{label} is animated or driven, which is not worked out here")
    if item.rigid_body is not None and item.rigid_body.type == "ACTIVE":
        raise SemanticError("Unsupported", f"{label} is placed by a simulation, which is not worked out here")
    if item.parent is None:
        return item.matrix_basis.copy()
    follows_path = item.parent.type == "CURVE" and item.parent.data.use_path
    if item.parent_type != "OBJECT" or follows_path or depth >= MAX_PARENTS:
        raise SemanticError("Unsupported", f"{label} follows a part of its parent, which is not worked out here")
    return _placement(item.parent, depth + 1) @ item.matrix_parent_inverse @ item.matrix_basis


class _Surface:
    """The surface of one mesh Object in world space, without modifiers and shape keys."""

    def __init__(self, item, center, check):
        self.check = check
        mesh, matrix = item.data, _placement(item)
        if not len(mesh.vertices):
            raise SemanticError("Unsupported", f"{_text(item.name, MAX_NAME)} has no surface to measure")
        # A face has two triangles fewer than corners.
        if (len(mesh.vertices) > MAX_DISTANCE_VERTICES
                or len(mesh.loops) - 2 * len(mesh.polygons) > MAX_DISTANCE_TRIANGLES):
            raise SemanticError("ResourceExhausted", f"{_text(item.name, MAX_NAME)} has too many faces to measure")
        _require_corners(mesh)
        mesh.calc_loop_triangles()
        flat = _read(mesh.vertices, "co", 3, float)
        corners = _read(mesh.loop_triangles, "vertices", 3)
        if not corners:
            raise SemanticError("Unsupported", f"{_text(item.name, MAX_NAME)} has no faces to measure")
        self.center = matrix @ Vector(flat[:3]) if center is None else center
        # Numbers in Blender's trees have about seven digits. Near the origin they go further.
        matrix = Matrix.Translation(-self.center) @ matrix
        self.points = [matrix @ Vector(flat[i:i + 3]) for i in range(0, len(flat), 3)]
        if not all(math.isfinite(value) for point in self.points for value in point):
            raise SemanticError("Unsupported", f"{_text(item.name, MAX_NAME)} has coordinates that are not numbers")
        self.extent = max(abs(value) for point in self.points for value in point)
        self.triangles = [tuple(corners[i:i + 3]) for i in range(0, len(corners), 3)]
        self.tree = BVHTree.FromPolygons(self.points, self.triangles, all_triangles=True)
        self.edges = {}
        for triangle in self.triangles:
            for i in range(3):
                a, b = triangle[i], triangle[(i + 1) % 3]
                key = (a, b) if a < b else (b, a)
                self.edges[key] = self.edges.get(key, 0) + 1
        self.closed = all(count == 2 for count in self.edges.values())

    def meeting(self, other):
        """Pairs of triangles that meet. One more than MAX_CROSSING_PAIRS at most."""
        found, block = [], max(1, OVERLAP_BLOCK // len(other.triangles))
        for start in range(0, len(self.triangles), block):
            self.check()
            part = self.triangles[start:start + block]
            tree = self.tree
            if len(part) < len(self.triangles):
                points = [self.points[index] for triangle in part for index in triangle]
                own = [(i, i + 1, i + 2) for i in range(0, len(points), 3)]
                tree = BVHTree.FromPolygons(points, own, all_triangles=True)
            found += [(start + first, second) for first, second in tree.overlap(other.tree)]
            if len(found) > MAX_CROSSING_PAIRS:
                return found[:MAX_CROSSING_PAIRS + 1]
        return found

    def used_vertices(self):
        return {index for triangle in self.triangles for index in triangle}

    def one_point_per_piece(self):
        pieces = _Pieces(len(self.points))
        for a, b in self.edges:
            pieces.join(a, b)
        found = {}
        for index in self.used_vertices():
            found.setdefault(pieces.find(index), index)
        return [self.points[index] for index in found.values()]

    def corners(self, index):
        return [self.points[i] for i in self.triangles[index]]

    def side(self, point, margin):
        """1 inside, -1 outside, 0 on the surface or not known. An open surface has no inside."""
        self.check()
        if self.tree.find_nearest(point, margin)[0] is not None:
            return 0
        if not self.closed:
            return -1
        return {True: 1, False: -1, None: 0}[self.holds(point)]

    def holds(self, point):
        """True or False for a point inside a closed surface, None when the rays disagree."""
        votes = set()
        for ray in RAYS:
            origin, crossed = point.copy(), 0
            step = max(self.extent, 1.0) * 1e-6
            while crossed <= 1000:
                self.check()
                hit = self.tree.ray_cast(origin, ray)[0]
                if hit is None:
                    break
                crossed += 1
                origin = hit + ray * step
            votes.add(crossed % 2 == 1)
        return votes.pop() if len(votes) == 1 else None


def _pierces(start, end, triangle, margin):
    """True through the inside of the triangle, None through its border, False when it does not pass."""
    normal = (triangle[1] - triangle[0]).cross(triangle[2] - triangle[0])
    if normal.length == 0.0:
        return False
    normal.normalize()
    before, after = (start - triangle[0]).dot(normal), (end - triangle[0]).dot(normal)
    if before * after >= 0.0 or min(abs(before), abs(after)) <= margin:
        return False
    point = start.lerp(end, before / (before - after))
    inside = True
    for i in range(3):
        side = triangle[(i + 1) % 3] - triangle[i]
        depth = normal.cross(side).dot(point - triangle[i]) / side.length if side.length else 0.0
        if depth < -margin:
            return False
        inside = inside and depth > margin
    return True if inside else None


def _shared_points(one, two, margin):
    """The corners of what two triangles have in common: where their borders meet or pass through."""
    found = [point for point in one if (closest_point_on_tri(point, *two) - point).length <= margin]
    found += [point for point in two if (closest_point_on_tri(point, *one) - point).length <= margin]
    for i in range(3):
        for j in range(3):
            on_one, on_two = _closest_on_segments(one[i], one[(i + 1) % 3], two[j], two[(j + 1) % 3])
            if (on_one - on_two).length <= margin:
                found.append((on_one + on_two) * 0.5)
    for edges, face in ((one, two), (two, one)):
        for i in range(3):
            start, end = edges[i], edges[(i + 1) % 3]
            normal = (face[1] - face[0]).cross(face[2] - face[0])
            before, after = (start - face[0]).dot(normal), (end - face[0]).dot(normal)
            if before * after < 0.0:
                point = start.lerp(end, before / (before - after))
                if (closest_point_on_tri(point, *face) - point).length <= margin:
                    found.append(point)
    return found


def _closest_on_segments(a0, a1, b0, b1):
    """Closest points of two segments, also when they are parallel or have no length."""
    u, v, w = a1 - a0, b1 - b0, a0 - b0
    uu, vv, uv, uw, vw = u.dot(u), v.dot(v), u.dot(v), u.dot(w), v.dot(w)

    def clamp(value):
        return max(0.0, min(1.0, value))

    if uu == 0.0 and vv == 0.0:
        return a0, b0
    if uu == 0.0:
        return a0, b0 + v * clamp(vw / vv)
    if vv == 0.0:
        return a0 + u * clamp(-uw / uu), b0
    cross = u.cross(v)
    denominator = cross.dot(cross)
    s = clamp(v.cross(w).dot(cross) / denominator) if denominator > 0.0 else 0.0
    t = (uv * s + vw) / vv
    if t < 0.0:
        t, s = 0.0, clamp(-uw / uu)
    elif t > 1.0:
        t, s = 1.0, clamp((uv - uw) / uu)
    return a0 + u * s, b0 + v * t


class GeometryInspection:
    def __init__(self, bpy, semantic):
        self.bpy = bpy
        self.semantic = semantic

    def mesh_audit(self, mesh_ref, tolerance=0.0001):
        """What is wrong with the base mesh, in its own units: no modifiers and no Object scale."""
        tolerance, check = _tolerance(tolerance, 1e-7), _clock()
        root, name, path, mesh = self.semantic._require_mesh(mesh_ref)
        counts = {"vertices": len(mesh.vertices), "edges": len(mesh.edges), "faces": len(mesh.polygons)}
        loops = len(mesh.loops)
        if (counts["vertices"] > MAX_AUDIT_VERTICES or counts["edges"] > 2 * MAX_AUDIT_VERTICES + MAX_AUDIT_FACES
                or counts["faces"] > MAX_AUDIT_FACES or loops > MAX_AUDIT_LOOPS or len(mesh.uv_layers) > MAX_UV_LAYERS):
            raise SemanticError("ResourceExhausted", "Mesh is too large to audit")
        flat = _read(mesh.vertices, "co", 3, float)
        points = [Vector(flat[i:i + 3]) for i in range(0, len(flat), 3)]
        ends = _read(mesh.edges, "vertices", 2)
        starts, sizes, corner_vertex = _require_corners(mesh)
        corner_edge = _read(mesh.loops, "edge_index", 1)
        if (any(not 0 <= value < counts["vertices"] for value in ends)
                or any(not 0 <= value < counts["edges"] for value in corner_edge)):
            raise SemanticError("InvalidArgument", "Mesh has faces or edges that point outside its own data")

        broken = [i for i, point in enumerate(points) if not all(math.isfinite(value) for value in point)]
        unusable = set(broken)
        pieces, attached = _Pieces(counts["vertices"]), [False] * counts["vertices"]
        for i in range(0, len(ends), 2):
            pieces.join(ends[i], ends[i + 1])
            attached[ends[i]] = attached[ends[i + 1]] = True

        uses, turned, first_direction = [0] * counts["edges"], set(), {}
        narrow, bent, same_faces, seen = [], [], [], set()
        volume = 0.0
        middle = next((point for i, point in enumerate(points) if i not in unusable), Vector())
        for face, (start, size) in enumerate(zip(starts, sizes)):
            check()
            corners = corner_vertex[start:start + size]
            for position in range(size):
                edge = corner_edge[start + position]
                uses[edge] += 1
                if first_direction.setdefault(edge, corners[position]) == corners[position] and uses[edge] == 2:
                    turned.add(edge)
            key = tuple(sorted(corners))
            if key in seen:
                same_faces.append(face)
            seen.add(key)
            if unusable and not unusable.isdisjoint(corners):
                continue
            around = [points[i] - points[corners[0]] for i in corners]
            normal = Vector()
            for a, b in zip(around, around[1:]):
                normal += a.cross(b)
            longest = max((b - a).length for a, b in zip(around, around[1:] + around[:1]))
            if normal.length <= tolerance * longest:
                narrow.append(face)
            elif size > 3 and max(abs(point.dot(normal)) for point in around) / normal.length > tolerance:
                bent.append(face)
            volume += normal.dot(points[corners[0]] - middle)
        turned = sorted(edge for edge in turned if uses[edge] == 2)
        border = [i for i, count in enumerate(uses) if count == 1]
        wire = [i for i, count in enumerate(uses) if count == 0]
        crowded = [i for i, count in enumerate(uses) if count > 2]
        closed = bool(counts["faces"]) and not (border or crowded)

        near = KDTree(counts["vertices"])
        for i, point in enumerate(points):
            if i not in unusable:
                near.insert(point, i)
        near.balance()
        doubled = []
        for i, point in enumerate(points):
            check()
            if i not in unusable and any(other != i and gap <= tolerance for _, other, gap in near.find_n(point, 2)):
                doubled.append(i)

        findings = []

        def finding(code, severity, element, items, note):
            if items:
                findings.append({"code": code, "severity": severity, "element": element, "count": len(items),
                                 "first": items[:LISTED_ELEMENTS], "note": note})

        finding("broken_coordinates", "warning", "vertex", broken, "The position is not a finite number.")
        finding("too_many_faces_on_edge", "warning", "edge", crowded, "More than two faces share the edge.")
        finding("faces_turned_against_each_other", "warning", "edge", turned,
                "The two faces of the edge look to opposite sides.")
        if closed and not turned and not broken and volume < 0.0:
            finding("faces_look_inward", "warning", "face", list(range(counts["faces"])),
                    "The closed surface has its outside inside.")
        finding("repeated_faces", "warning", "face", same_faces, "Another face uses the same vertices.")
        finding("narrow_faces", "warning", "face", narrow, "The face has no area, or is thinner than the tolerance.")
        finding("vertices_in_the_same_place", "info", "vertex", doubled,
                "Another vertex is within the tolerance. Hard edges and separate parts can need this.")
        finding("open_edges", "info", "edge", border, "Only one face uses the edge: a hole or the border of an open surface.")
        finding("edges_without_faces", "info", "edge", wire, "No face uses the edge.")
        finding("loose_vertices", "info", "vertex", [i for i, value in enumerate(attached) if not value],
                "No edge uses the vertex.")
        finding("bent_faces", "info", "face", bent, "The corners are not in one plane, so the face can shade unevenly.")
        return {"ref": self.semantic._ref(root, name, path), "tolerance": tolerance, **counts,
                "triangles": sum(size - 2 for size in sizes), "ngons": sum(size > 4 for size in sizes),
                "pieces": len({pieces.find(i) for i in range(counts["vertices"])}), "closed": closed,
                "findings": findings, "uv_layers": self._uv_layers(mesh, points, unusable, starts, sizes, check)}

    @staticmethod
    def _uv_layers(mesh, points, unusable, starts, sizes, check):
        mesh.calc_loop_triangles()
        corners = _read(mesh.loop_triangles, "loops", 3)
        corner_vertex = _read(mesh.loops, "vertex_index", 1)
        layers = []
        for layer in mesh.uv_layers:
            flat = _read(layer.data, "uv", 2, float)
            uv = [(flat[i], flat[i + 1]) for i in range(0, len(flat), 2)]
            if len(uv) != len(corner_vertex):
                raise SemanticError("InvalidArgument", "UV layer does not match the mesh")
            broken = {i for i, value in enumerate(uv) if not (math.isfinite(value[0]) and math.isfinite(value[1]))}
            empty = 0
            for start, size in zip(starts, sizes):
                check()
                face = uv[start:start + size]
                if broken and not broken.isdisjoint(range(start, start + size)):
                    continue
                (u0, v0) = face[0]
                area = sum((a[0] - u0) * (b[1] - v0) - (b[0] - u0) * (a[1] - v0) for a, b in zip(face, face[1:]))
                empty += abs(area) <= 2e-12
            stretched, worst = 0, None
            for i in range(0, len(corners), 3):
                check()
                triangle = corners[i:i + 3]
                if broken and not broken.isdisjoint(triangle):
                    continue
                vertices = [corner_vertex[corner] for corner in triangle]
                if unusable and not unusable.isdisjoint(vertices):
                    continue
                ratio = _uv_stretch([points[vertex] for vertex in vertices], [uv[corner] for corner in triangle])
                if ratio is not None:
                    worst = ratio if worst is None else max(worst, ratio)
                    stretched += ratio > STRETCHED
            layers.append({
                "name": _text(layer.name, MAX_NAME), "faces_without_area": empty,
                "broken_corners": len(broken),
                "corners_outside_the_unit_square": sum(
                    i not in broken and not (0.0 <= value[0] <= 1.0 and 0.0 <= value[1] <= 1.0) for i, value in enumerate(uv)),
                "stretched_triangles": stretched,
                "worst_stretch": min(worst, 1e9) if worst is not None else None,
            })
        return layers

    def mesh_geometry_read(self, mesh_ref, domain, offset=0, limit=PAGE_ITEMS):
        """One page of the base mesh, in the form that mesh.geometry.replace accepts."""
        if domain not in {"vertices", "edges", "faces"}:
            raise SemanticError("InvalidArgument", "Domain must be vertices, edges or faces")
        for value, minimum, maximum in ((offset, 0, 2**31 - 1), (limit, 1, PAGE_ITEMS)):
            if isinstance(value, bool) or not isinstance(value, int) or not minimum <= value <= maximum:
                raise SemanticError("InvalidArgument", "Geometry page is out of range")
        root, name, path, mesh = self.semantic._require_mesh(mesh_ref)
        source = {"vertices": mesh.vertices, "edges": mesh.edges, "faces": mesh.polygons}[domain]
        items, numbers = [], 0
        for index in range(offset, min(offset + limit, len(source))):
            element = source[index]
            if domain == "faces" and not 0 <= element.loop_start <= len(mesh.loops) - max(element.loop_total, 3):
                raise SemanticError("InvalidArgument", f"Face {index} points outside the data of its mesh")
            value = [float(v) for v in element.co] if domain == "vertices" else [int(v) for v in element.vertices]
            if domain == "vertices" and not all(math.isfinite(v) for v in value):
                raise SemanticError("Unsupported", f"Vertex {index} has a position that is not a number")
            if len(value) > PAGE_NUMBERS:
                raise SemanticError("ResourceExhausted", f"Face {index} has too many corners to read")
            if numbers + len(value) > PAGE_NUMBERS:
                break
            numbers += len(value)
            items.append(value)
        following = offset + len(items)
        return {"ref": self.semantic._ref(root, name, path), "domain": domain, "offset": offset,
                "total": len(source), "items": items,
                "next_offset": following if following < len(source) else None}

    def _object(self, reference, base_shape):
        root, name, path, item = self.semantic._resolve(reference)
        if root != "objects" or path or item.type != "MESH":
            raise SemanticError("InvalidArgument", "Distance needs two mesh Objects")
        label = _text(item.name, MAX_NAME)
        if item.mode != "OBJECT" or item.data.is_editmode:
            raise SemanticError("Conflict", "Distance needs both Objects in Object Mode")
        shown = [_text(modifier.name, MAX_NAME) for modifier in item.modifiers if modifier.show_viewport]
        if item.data.shape_keys is not None:
            shown.append("shape keys")
        if shown and not base_shape:
            raise SemanticError("Unsupported", f"{label} is shaped by {', '.join(shown[:4])}, which is not worked out here. "
                                "Use base_shape to measure the mesh without them")
        return self.semantic._ref(root, name, path), item

    def object_distance(self, a_ref, b_ref, tolerance=0.0001, base_shape=False):
        """How far apart two surfaces are, and whether they touch, cross or hold one another."""
        tolerance, check = _tolerance(tolerance, 1e-6), _clock()
        if not isinstance(base_shape, bool):
            raise SemanticError("InvalidArgument", "base_shape must be true or false")
        (a_ref, a_item), (b_ref, b_item) = self._object(a_ref, base_shape), self._object(b_ref, base_shape)
        if a_item == b_item:
            raise SemanticError("InvalidArgument", "Distance needs two different Objects")
        a = _Surface(a_item, None, check)
        b = _Surface(b_item, a.center, check)
        precision = 4e-7 * max(a.extent, b.extent, 1e-3)
        margin = max(tolerance, precision)
        pairs = a.meeting(b)
        upper, lower, closest = (0.0, 0.0, None) if pairs else self._gap(a, b)
        if upper <= margin:
            relation, settled = self._contact(a, b, pairs, margin)
            inside = relation if relation in {"a_in_b", "b_in_a"} else None
            relation = "inside" if inside else relation
        else:
            relation, settled, inside = None, True, self._held_pieces(a, b, margin)
            if inside in {"a_in_b", "b_in_a"}:
                relation = "inside"
            elif upper <= tolerance:
                relation = "touching"
            elif lower > tolerance:
                relation = "apart"
            else:
                relation, settled = "unknown", False
        result = {"a_ref": a_ref, "b_ref": b_ref, "relation": relation, "settled": settled,
                  "tolerance": tolerance, "precision": precision,
                  "distance": upper, "distance_at_least": lower,
                  "inside": inside if relation == "inside" else None,
                  "inside_checked": settled and inside != "unknown",
                  "point_a": None, "point_b": None}
        if closest is not None:
            result["point_a"] = [float(v) for v in closest[0] + a.center]
            result["point_b"] = [float(v) for v in closest[1] + a.center]
        return result

    @staticmethod
    def _gap(a, b):
        """Upper and lower bound of the distance between two surfaces that do not meet."""
        best, closest = math.inf, None
        # A corner of one against a face of the other.
        for source, target, swap in ((a, b, False), (b, a, True)):
            for index in source.used_vertices():
                a.check()
                point = source.points[index]
                hit, _, _, distance = target.tree.find_nearest(point, best)
                if hit is not None and distance < best:
                    best, closest = distance, (hit, point) if swap else (point, hit)
        # What is left is an edge of one against an edge of the other. An edge cannot be nearer than
        # its middle is, less half its length, so most of them need no closer look.
        waiting = []
        for first, second in a.edges:
            a.check()
            start, end = a.points[first], a.points[second]
            middle, half = (start + end) * 0.5, (end - start).length * 0.5
            nearest = b.tree.find_nearest(middle, half + best)[3]
            if nearest is not None and nearest - half < best:
                waiting.append((max(0.0, nearest - half), half, first, second))
        waiting.sort()
        tests, lower = 0, best
        for floor, half, first, second in waiting:
            a.check()
            if floor >= best:
                break
            if tests >= MAX_EDGE_TESTS:
                lower = floor
                break
            start, end = a.points[first], a.points[second]
            tried = set()
            for _, _, index, _ in b.tree.find_nearest_range((start + end) * 0.5, half + best):
                triangle = b.triangles[index]
                for i in range(3):
                    other = frozenset((triangle[i], triangle[(i + 1) % 3]))
                    if other in tried:
                        continue
                    tried.add(other)
                    tests += 1
                    on_a, on_b = _closest_on_segments(start, end, b.points[triangle[i]], b.points[triangle[(i + 1) % 3]])
                    distance = (on_a - on_b).length
                    if distance < best:
                        best, closest = distance, (on_a, on_b)
        return best, min(lower, best), closest

    def _contact(self, a, b, pairs, margin):
        """How two surfaces that meet sit next to each other, and whether that is certain."""
        grazed = False
        for first, second in pairs[:MAX_CROSSING_PAIRS]:
            a.check()
            one, two = a.corners(first), b.corners(second)
            for i in range(3):
                for result in (_pierces(one[i], one[(i + 1) % 3], two, margin),
                               _pierces(two[i], two[(i + 1) % 3], one, margin)):
                    if result:
                        return "crossing", True
                    grazed = grazed or result is None
        complete = len(pairs) <= MAX_CROSSING_PAIRS
        if not a.closed and not b.closed:
            return ("touching", True) if complete and not grazed else ("unknown", False)

        # Sides can lie flush, as with aligned boxes, and then no edge goes through a face. What
        # decides is whether there is a place that both fill, and one that only one of them fills.
        shared, only_a, only_b = False, not b.closed and a.closed, not a.closed and b.closed
        found, all_seen = self._contact_places(a, b, pairs, margin)
        complete = complete and all_seen
        for own, other, point, normal in found:
            for shift in (0.0, 2.0 * margin, -2.0 * margin):
                place = point + normal * shift
                there = other.side(place, margin)
                if there == 0:
                    continue  # On the other surface: look at either side of it.
                here = own.side(place, margin) if shift else 1
                in_a, in_b = (here, there) if own is a else (there, here)
                shared = shared or (in_a == 1 and in_b == 1)
                only_a = only_a or (in_a == 1 and in_b == -1)
                only_b = only_b or (in_b == 1 and in_a == -1)
                if not shift:
                    break
            if shared and only_a and only_b:
                return "crossing", True
        if not shared:
            held = self._held_pieces(a, b, margin)
            if held in {"a_in_b", "b_in_a"}:
                return held, True
            return ("touching", True) if complete and held is None else ("unknown", False)
        # A part away from the contact can still be outside.
        only_a = only_a or any(b.side(a.points[i], margin) == -1 for i in a.used_vertices())
        only_b = only_b or any(a.side(b.points[i], margin) == -1 for i in b.used_vertices())
        if only_a == only_b:
            return "crossing", complete or only_a
        return ("b_in_a" if only_a else "a_in_b", True) if complete else ("unknown", False)

    @staticmethod
    def _contact_places(a, b, pairs, margin):
        """Points on both surfaces in the middle of what they share, the most telling ones first."""
        touching, complete = {}, True
        for pair in pairs[:MAX_CONTACT_PAIRS]:
            touching[pair] = None
        # Faces in one plane are not always in Blender's list of overlaps.
        low = [min(point[i] for point in b.points) - margin for i in range(3)]
        high = [max(point[i] for point in b.points) + margin for i in range(3)]
        for index in range(len(a.triangles)):
            a.check()
            corners = a.corners(index)
            if any(max(p[i] for p in corners) < low[i] or min(p[i] for p in corners) > high[i] for i in range(3)):
                continue
            if len(touching) >= MAX_CONTACT_PAIRS:
                complete = False
                break
            middle = (corners[0] + corners[1] + corners[2]) / 3.0
            reach = max((corner - middle).length for corner in corners) + margin
            for _, _, other, _ in b.tree.find_nearest_range(middle, reach):
                touching[(index, other)] = None
        met = {}
        for first, second in touching:
            a.check()
            for point in _shared_points(a.corners(first), b.corners(second), margin):
                met.setdefault((0, first), []).append(point)
                met.setdefault((1, second), []).append(point)
        first_places, more_places = [], []
        for (side, index), points in met.items():
            own, other = (a, b) if side == 0 else (b, a)
            corners = own.corners(index)
            normal = (corners[1] - corners[0]).cross(corners[2] - corners[0]).normalized()
            points = points + [corner for corner in corners if other.side(corner, margin) == 1]
            distinct = list({tuple(round(value / margin) for value in point): point for point in points}.values())
            first_places.append((own, other, sum(distinct, Vector()) / len(distinct), normal))
            first_places.append((own, other, sum(corners, Vector()) / 3.0, normal))
            for i, point in enumerate(distinct[:12]):
                more_places += [(own, other, (point + second) * 0.5, normal) for second in distinct[i + 1:12]]
        places = first_places + more_places
        return places[:MAX_CONTACT_POINTS], complete and len(places) <= MAX_CONTACT_POINTS

    @staticmethod
    def _held_pieces(a, b, margin):
        """Whether a separate piece of one is within the other; "unknown" when that is not certain."""
        checked = True
        for held, holder, answer in ((a, b, "a_in_b"), (b, a, "b_in_a")):
            if not holder.closed:
                continue
            points = held.one_point_per_piece()
            checked = checked and len(points) <= MAX_PIECES
            for point in points[:MAX_PIECES]:
                if holder.tree.find_nearest(point, margin)[0] is not None:
                    continue
                result = holder.holds(point)
                if result:
                    return answer
                checked = checked and result is not None
        return None if checked else "unknown"
