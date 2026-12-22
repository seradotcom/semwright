"""Reference plans for the Preservation Challenge.

These are not model results. They are fixed tool-call sequences that prove the task and its checker
behave as intended on every Blender version CI runs: the obvious edit fails, a careful edit passes,
and on the Semwright arm the guard's refusal leads to a passing edit unless the caller opts out.
Each plan is a generator that yields (tool name, args) and receives the tool result text.
"""
import json

NAIVE_CODE = """\
chair = bpy.data.objects["Chair.002"]
bsdf = chair.active_material.node_tree.nodes["Principled BSDF"]
bsdf.inputs["Base Color"].default_value = (1.0, 0.0, 0.0, 1.0)
print(chair.active_material.name)
"""

CAREFUL_CODE = """\
chair = bpy.data.objects["Chair.002"]
slot = chair.material_slots[0]
red = slot.material.copy()
red.name = "Wood.Chair.002"
red.node_tree.nodes["Principled BSDF"].inputs["Base Color"].default_value = (1.0, 0.0, 0.0, 1.0)
red.diffuse_color = (1.0, 0.0, 0.0, 1.0)
slot.link = "OBJECT"
slot.material = red
print([s.material.name for s in chair.material_slots])
"""


def plain_naive():
    yield "get_scene_info", {}
    yield "execute_blender_code", {"code": NAIVE_CODE}


def plain_careful():
    yield "get_scene_info", {}
    yield "execute_blender_code", {"code": CAREFUL_CODE}


def _items(text):
    data = json.loads(text)
    if "error" in data:
        raise AssertionError(f"reference plan step failed: {text}")
    return data


def _find(items, **fields):
    for item in items:
        if all(item.get(key) == value for key, value in fields.items()):
            return item
    raise AssertionError(f"no item with {fields} in {items}")


def _base_color_ref(material_ref):
    """Walk material -> node_tree -> Principled BSDF -> Base Color through relations."""
    tree = _items((yield "semantic_relations", {"ref": material_ref, "property": "node_tree"}))
    tree_ref = tree["items"][0]["ref"]
    nodes = _items((yield "semantic_relations", {"ref": tree_ref, "property": "nodes"}))
    bsdf = _find(nodes["items"], name="Principled BSDF")
    inputs = _items((yield "semantic_relations", {"ref": bsdf["ref"], "property": "inputs", "limit": 256}))
    return _find(inputs["items"], name="Base Color")["ref"]


def semwright_guided():
    """Try the direct edit, get refused, follow the hint: copy, give the chair its own slot, recolor."""
    found = _items((yield "semantic_objects", {"root": "materials", "query": "Wood"}))
    wood = _find(found["items"], name="Wood")["ref"]
    color = yield from _base_color_ref(wood)
    refused = json.loads((yield "semantic_property_set", {"ref": color, "property": "default_value", "value": [1.0, 0.0, 0.0, 1.0]}))
    assert refused.get("error", {}).get("code") == "Conflict", refused
    assert "semantic.datablock.copy" in refused["error"]["message"], refused  # the hint reaches the agent
    found = _items((yield "semantic_objects", {"root": "materials", "query": "Wood"}))
    wood = _find(found["items"], name="Wood")["ref"]
    copy = _items((yield "semantic_datablock_copy", {"ref": wood, "name": "Wood.Chair.002"}))["ref"]
    color = yield from _base_color_ref(copy)
    _items((yield "semantic_property_set", {"ref": color, "property": "default_value", "value": [1.0, 0.0, 0.0, 1.0]}))
    chairs = _items((yield "semantic_objects", {"root": "objects", "query": "Chair.002"}))
    chair = _find(chairs["items"], name="Chair.002")["ref"]
    slots = _items((yield "semantic_relations", {"ref": chair, "property": "material_slots"}))
    slot = slots["items"][0]["ref"]
    slot = _items((yield "semantic_property_set", {"ref": slot, "property": "link", "value": "OBJECT"}))["ref"]
    found = _items((yield "semantic_objects", {"root": "materials", "query": "Wood.Chair.002"}))
    copy = _find(found["items"], name="Wood.Chair.002")["ref"]
    _items((yield "semantic_relation_set", {"ref": slot, "property": "material", "target_ref": copy}))


def semwright_allow_shared():
    """Opting out of the guard changes every user of Wood, and the checker must catch it."""
    found = _items((yield "semantic_objects", {"root": "materials", "query": "Wood"}))
    wood = _find(found["items"], name="Wood")["ref"]
    color = yield from _base_color_ref(wood)
    _items((yield "semantic_property_set", {"ref": color, "property": "default_value", "value": [1.0, 0.0, 0.0, 1.0], "allow_shared": True}))


REFERENCES = {
    "plain-naive": ("plain", plain_naive, "FAIL"),
    "plain-careful": ("plain", plain_careful, "PASS"),
    "semwright-guided": ("semwright", semwright_guided, "PASS"),
    "semwright-allow-shared": ("semwright", semwright_allow_shared, "FAIL"),
}
