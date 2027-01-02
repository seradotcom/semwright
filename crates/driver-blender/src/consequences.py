"""What a planned change does to the rest of the document.

A plan replays typed changes, and Blender then moves, reshapes or hides other Objects by itself: a
lamp parented to a table goes where the table goes. None of that is stored, so comparing stored
values cannot show it. This module reads who uses what and where everything ends up, and the driver
compares both before and after the changes.

`observe` alters the open document (it shows hidden Objects and plays other frames), so it is only
for a document that is opened again right after it.
"""
import array
import hashlib
import time

from .semantic import MAX_NAME, ROOTS, STATE_CONTENT_ROOTS, SemanticError, _runtime_only, _text

MAX_IDS = 4096
MAX_USES = 40_000
MAX_FOCUS = 1024
MAX_ROWS = 2400
MAX_FRAMES = 24
# Vertices read to compare shapes, in one observation.
MAX_VERTICES = 4_000_000
# Instances read in one observation.
MAX_INSTANCES = 200_000
# Frames with keys, over all actions.
MAX_KEYS = 20_000
# Seconds for the frames other than the current one. A scene that is slow to play is only read at
# the current one, and the answer says so.
OTHER_FRAMES_FOR = 5.0
# A matrix is rounded to this many decimals, which also fits more Objects in one answer.
DECIMALS = 5
MESH_LIKE = {"CURVE", "SURFACE", "FONT", "META"}
NO_GEOMETRY = {"ARMATURE", "CAMERA", "EMPTY", "LATTICE", "LIGHT", "LIGHT_PROBE", "SPEAKER", "VOLUME"}
# Parts of a final geometry that are read for their points.
POINTS = ("curves", "pointcloud")
SIMULATED = {"CLOTH", "DYNAMIC_PAINT", "FLUID", "SOFT_BODY"}


def _rounded(matrix):
    # Adding zero turns -0.0 into 0.0.
    return [round(value, DECIMALS) + 0.0 for row in matrix[:3] for value in row]


def _short(digest):
    return digest.hexdigest()[:16]


class Consequences:
    def __init__(self, bpy):
        self.bpy = bpy

    def _roots(self):
        return sorted(set(ROOTS) | set(STATE_CONTENT_ROOTS))

    def _names(self):
        """Every local datablock with the identity a state snapshot gives it."""
        names = {}
        for root in self._roots():
            for item in getattr(self.bpy.data, root, None) or ():
                if getattr(item, "library", None) is None and not _runtime_only(root, item):
                    names[item] = {"root": root, "name": _text(item.name, MAX_NAME)}
        return names

    def references(self):
        """The datablocks and which one uses which, as pairs of positions in `ids`."""
        names = self._names()
        complete = len(names) <= MAX_IDS
        ids = list(names)[:MAX_IDS]
        place = {item: index for index, item in enumerate(ids)}
        uses = []
        for item, users in self.bpy.data.user_map().items():
            if item not in place:
                continue
            uses += [[place[user], place[item]] for user in users if user in place and user != item]
        uses.sort()
        complete = complete and len(uses) <= MAX_USES
        return {"ids": [names[item] for item in ids], "uses": uses[:MAX_USES], "complete": complete}

    def key_frames(self):
        """Each action with the whole frames where it has keys. A key outside every scene is never
        shown, and a script can write one at a frame that no whole number here can hold."""
        found, left = {}, MAX_KEYS
        first = min(scene.frame_start for scene in self.bpy.data.scenes)
        last = max(scene.frame_end for scene in self.bpy.data.scenes)
        for action in self.bpy.data.actions:
            if action.library is not None:
                continue
            if hasattr(action, "layers"):
                curves = [curve for layer in action.layers for strip in layer.strips
                          for bag in getattr(strip, "channelbags", ()) for curve in bag.fcurves]
            else:
                curves = list(action.fcurves)
            frames = set()
            for curve in curves:
                left -= len(curve.keyframe_points)
                if left < 0:
                    return {"actions": found, "complete": False}
                frames.update(round(key.co.x) for key in curve.keyframe_points if first <= key.co.x <= last)
            found[_text(action.name, MAX_NAME)] = sorted(frames)
        return {"actions": found, "complete": True}

    def observe(self, focus, frames=()):
        """Where every Object ends up. `focus` names those that something planned can reach: only
        they are shown when they are hidden, and read for their shape and at other frames, which
        are the start, the middle and the end of each scene and the ones in `frames`."""
        if not isinstance(focus, list) or len(focus) > MAX_FOCUS or not all(isinstance(name, str) for name in focus):
            raise SemanticError("InvalidArgument", "focus must list at most 1024 Object names")
        if not isinstance(frames, (list, tuple)) or len(frames) > MAX_FRAMES or not all(type(frame) is int for frame in frames):
            raise SemanticError("InvalidArgument", "frames must list at most 24 whole frames")
        bpy, gaps = self.bpy, []
        focus = {item for name in focus if (item := bpy.data.objects.get((name, None))) is not None}
        # Metaballs melt together by their names, without a reference between them.
        if any(item.type == "META" for item in focus):
            focus |= {item for item in bpy.data.objects if item.type == "META" and item.library is None}
        rows, budget = {}, [MAX_VERTICES, MAX_INSTANCES]
        for scene in bpy.data.scenes:
            shown, rendered = set(), set()
            for layer in scene.view_layers:
                layer.update()
                shown |= {item for item in layer.objects if item.visible_get(view_layer=layer)}
                rendered |= self._rendered(layer.layer_collection)
            # Read before anything is shown too: an instancer stops drawing what is hidden.
            hidden = self._drawn(scene, focus, budget, gaps)
            for layer in scene.view_layers:
                self._reveal(layer, focus)
            places = list(self._places(scene, focus, budget, gaps))
            drawn = self._drawn(scene, focus, budget, gaps)
            for item, matrix, shape in places:
                if len(rows) >= MAX_ROWS:
                    gaps.append(f"Objects after the first {MAX_ROWS}")
                    break
                rows[scene, item] = {
                    "scene": _text(scene.name, MAX_NAME), "name": _text(item.name, MAX_NAME),
                    "matrix": matrix, "shape": shape,
                    "drawn": self._both(hidden.get(item), drawn.get(item)), "shown": item in shown,
                    "rendered": item in rendered and not item.hide_render, "later": {},
                }
        # Also in a document without animation: the one it is compared with can have some.
        if focus:
            self._other_frames(rows, focus, frames, gaps)
        unread = sorted({key[1].name for key, row in rows.items() if row["matrix"] is None and key[1] in focus})
        if unread:
            gaps.append(f"where {_text(unread[0], MAX_NAME)} and {len(unread) - 1} more Objects end up" if len(unread) > 1
                        else f"where {_text(unread[0], MAX_NAME)} ends up")
        self._unreadable(focus, gaps)
        return {"places": list(rows.values()), "gaps": list(dict.fromkeys(gaps))}

    @staticmethod
    def _with_nodes(item):
        return any(modifier.type == "NODES" for modifier in item.modifiers)

    @staticmethod
    def _both(one, other):
        return None if one is None and other is None else _short(hashlib.sha256(repr((one, other)).encode()))

    def _unreadable(self, focus, gaps):
        """Say what these Objects have that is not compared, rather than let it look unchanged."""
        found = {}
        for item in focus:
            kinds = {modifier.type for modifier in item.modifiers}
            if item.rigid_body or item.particle_systems or kinds & SIMULATED or self._simulates(item):
                found.setdefault("how simulations play out", []).append(item.name)
            if item.type == "VOLUME" or item.type == "GPENCIL":
                found.setdefault("the content of volumes and old grease pencil data", []).append(item.name)
            elif "NODES" in kinds and not hasattr(item, "evaluated_geometry"):
                found.setdefault("curves and points made by Geometry Nodes", []).append(item.name)
        for what, names in sorted(found.items()):
            name, rest = _text(min(names), MAX_NAME), len(names) - 1
            gaps.append(f"{what}, in {name}" + (f" and {rest} more Objects" if rest else ""))

    @staticmethod
    def _simulates(item):
        """Whether its Geometry Nodes, also inside groups, keep state from frame to frame."""
        seen = set()
        frontier = [modifier.node_group for modifier in item.modifiers if modifier.type == "NODES"]
        while frontier:
            tree = frontier.pop()
            if tree is None or tree in seen:
                continue
            seen.add(tree)
            for node in tree.nodes:
                if node.bl_idname == "GeometryNodeSimulationOutput":
                    return True
                frontier.append(getattr(node, "node_tree", None))
        return False

    def _drawn(self, scene, focus, budget, gaps):
        """For each Object in focus that instances others or has bones, a digest of them.

        A collection instance, duplicates on faces, particles and instances made by nodes draw
        other Objects in places that no Object has. One that draws nothing has a digest too: having
        none means that it was not read."""
        bones = {item for item in focus if item.type == "ARMATURE"}
        makers = {item for item in focus if item.instance_type != "NONE" or item.particle_systems or self._with_nodes(item)}
        found, shapes, empty = {}, {}, {}
        for layer in scene.view_layers:
            layer.update()
            graph = layer.depsgraph
            for item in bones - set(found):
                final = item.evaluated_get(graph)
                if final.is_evaluated and final.pose:
                    found[item] = [(bone.name, _rounded(bone.matrix)) for bone in final.pose.bones]
            if not makers:
                continue
            empty.update({item: [] for item in makers if item.evaluated_get(graph).is_evaluated})
            drawn = {}
            for one in graph.object_instances:
                if not one.is_instance:
                    continue
                maker = one.parent.original if one.parent else None
                if maker not in makers or maker in found:
                    continue
                budget[1] -= 1
                if budget[1] < 0:
                    gaps.append(f"instances after the first {MAX_INSTANCES}")
                    return {item: rows for item, rows in found.items() if item in bones}
                source, shape = one.object, None
                if source.type == "MESH" and source.data is not None:
                    key = source.data.as_pointer()
                    if key not in shapes:
                        shapes[key] = self._points(source.data, budget, gaps)
                    shape = shapes[key]
                drawn.setdefault(maker, []).append(repr((
                    source.name, source.type, shape, source.original.hide_render, _rounded(one.matrix_world))))
            found.update({item: sorted(rows) for item, rows in drawn.items()})
        return {item: _short(hashlib.sha256(repr(rows).encode())) for item, rows in {**empty, **found}.items()}

    @staticmethod
    def _points(mesh, budget, gaps):
        """A digest of a mesh, or None when there is no room left to read it."""
        count = len(mesh.vertices)
        budget[0] -= count
        if budget[0] < 0:
            gaps.append("the shape of every Object")
            return None
        points = array.array("f", bytes(12 * count))
        mesh.vertices.foreach_get("co", points)
        digest = hashlib.sha256(repr((count, len(mesh.edges), len(mesh.loops), len(mesh.polygons))).encode())
        digest.update(points.tobytes())
        return _short(digest)

    def _rendered(self, layer_collection):
        """Objects in some collection that the layer renders."""
        found, frontier = set(), [layer_collection]
        while frontier:
            one = frontier.pop()
            if one.collection.hide_render:
                continue
            if not one.exclude:
                found.update(one.collection.objects)
            frontier.extend(one.children)
        return found

    @staticmethod
    def _reveal(layer, focus):
        """Blender works out nothing for an Object that the layer does not show."""
        hidden = {item for item in focus if layer.objects.get(item.name) != item or not item.visible_get(view_layer=layer)}
        if not hidden:
            return

        def open_up(one):
            holds = not hidden.isdisjoint(one.collection.objects)
            for child in one.children:
                holds = open_up(child) or holds
            if holds:
                if one.exclude:
                    one.exclude = False
                one.hide_viewport = False
                one.collection.hide_viewport = False
            return holds

        open_up(layer.layer_collection)
        for item in hidden:
            item.hide_viewport = False
            if layer.objects.get(item.name) == item:
                item.hide_set(False, view_layer=layer)

    def _places(self, scene, focus, budget, gaps):
        """(Object, matrix, shape) for each Object of the scene, in the first layer that has it."""
        seen = set()
        for layer in scene.view_layers:
            layer.update()
            graph = layer.depsgraph
            for item in layer.objects:
                if item in seen or item.library is not None:
                    continue
                final = item.evaluated_get(graph)
                if not final.is_evaluated:
                    continue
                seen.add(item)
                shape = self._shape(item, final, budget, gaps) if item in focus else None
                yield item, self._matrix(final), shape
        for item in scene.objects:
            if item not in seen and item.library is None:
                yield item, None, None

    @staticmethod
    def _matrix(final):
        return _rounded(final.matrix_world)

    def _shape(self, item, final, budget, gaps):
        """A digest of the final geometry, in the Object's own space."""
        made = item.type in MESH_LIKE
        found = []
        try:
            if made or item.type == "MESH":
                mesh = final.to_mesh() if made else final.data
                if mesh is not None:
                    found.append(self._points(mesh, budget, gaps))
            if hasattr(final, "evaluated_geometry"):
                # Nodes can turn any of these into any other.
                whole = final.evaluated_geometry() if item.type not in NO_GEOMETRY else None
                found += [self._loose(getattr(whole, kind, None), budget, gaps) for kind in POINTS]
                found += self._strokes(getattr(whole, "grease_pencil", None), budget, gaps)
            elif item.type in {"CURVES", "POINTCLOUD"}:
                found.append(self._loose(final.data, budget, gaps))
            elif item.type == "GREASEPENCIL":
                found += self._strokes(final.data, budget, gaps)
        except (AttributeError, RuntimeError, TypeError):
            gaps.append("the shape of every Object")
            return None
        finally:
            if made:
                final.to_mesh_clear()
        found = [one for one in found if one is not None]
        return _short(hashlib.sha256(repr(found).encode())) if found and budget[0] >= 0 else None

    @staticmethod
    def _loose(data, budget, gaps):
        """A digest of hair curves, a point cloud or a drawing: where its points are and how thick."""
        if data is None:
            return None
        curves = getattr(data, "curves", None)
        digest = hashlib.sha256(repr(len(curves) if curves is not None else 0).encode())
        for name, field, width in (("position", "vector", 3), ("radius", "value", 1)):
            attribute = data.attributes.get(name)
            if attribute is None:
                continue
            count = len(attribute.data)
            budget[0] -= count
            if budget[0] < 0:
                gaps.append("the shape of every Object")
                return None
            values = array.array("f", bytes(4 * width * count))
            attribute.data.foreach_get(field, values)
            digest.update(values.tobytes())
        return _short(digest)

    def _strokes(self, data, budget, gaps):
        frames = [(layer.name, layer.current_frame()) for layer in data.layers] if data is not None else []
        return [(name, self._loose(frame.drawing, budget, gaps)) for name, frame in frames if frame]

    def _other_frames(self, rows, focus, frames, gaps):
        """Read the Objects in focus at other frames too."""
        until = time.monotonic() + OTHER_FRAMES_FOR
        budget, unread = [MAX_VERTICES, MAX_INSTANCES], []
        for scene in self.bpy.data.scenes:
            first, last, now = scene.frame_start, scene.frame_end, scene.frame_current
            for frame in [*dict.fromkeys((first, (first + last) // 2, last, *frames))]:
                if frame == now or not first <= frame <= last:
                    continue
                if time.monotonic() > until:
                    gaps.append("other moments of the animation")
                    return
                scene.frame_set(frame)
                places = list(self._places(scene, focus, budget, unread))
                drawn = self._drawn(scene, focus, budget, unread)
                if min(budget) < 0:
                    gaps.append("other moments of the animation")
                    return
                for item, matrix, shape in places:
                    if item in focus and (scene, item) in rows and matrix is not None:
                        digest = hashlib.sha256(repr((matrix, shape, drawn.get(item))).encode())
                        rows[scene, item]["later"][str(frame)] = _short(digest)
