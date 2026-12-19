"""Small, fail-closed validator for the shipped input-schema subset; no extra packages."""
import math


class CommandError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


def validate(value, schema, depth=0):
    if depth > 16:
        raise CommandError("InvalidArgument", "Nested input exceeds the limit")
    kind = schema.get("type")
    valid = {
        "object": lambda: isinstance(value, dict),
        "array": lambda: isinstance(value, list),
        "string": lambda: isinstance(value, str),
        "integer": lambda: isinstance(value, int) and not isinstance(value, bool),
        "number": lambda: isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value),
        "boolean": lambda: isinstance(value, bool),
    }
    if kind not in valid or not valid[kind]():
        raise CommandError("InvalidArgument", "Input type does not match command schema")
    if "enum" in schema and value not in schema["enum"]:
        raise CommandError("InvalidArgument", "Input value is not in the allowlist")
    if kind == "object":
        properties = schema.get("properties", {})
        if schema.get("additionalProperties") is not False:
            raise CommandError("InvalidArgument", "Host requires closed object schemas")
        if set(value) - set(properties) or set(schema.get("required", [])) - set(value):
            raise CommandError("InvalidArgument", "Unknown or missing command arguments")
        for key, child in value.items():
            validate(child, properties[key], depth + 1)
    elif kind == "array":
        if not schema.get("minItems", 0) <= len(value) <= schema.get("maxItems", 4096):
            raise CommandError("InvalidArgument", "Array length outside bounds")
        for child in value:
            validate(child, schema["items"], depth + 1)
    elif kind == "string":
        if "\x00" in value or not schema.get("minLength", 0) <= len(value) <= schema.get("maxLength", 65536):
            raise CommandError("InvalidArgument", "String length or contents invalid")
    elif kind in ("integer", "number"):
        if not schema.get("minimum", -math.inf) <= value <= schema.get("maximum", math.inf):
            raise CommandError("InvalidArgument", "Number outside bounds")


# Blender version compatibility helpers shared by the add-on and the sandboxed driver runtime.

def _live_property(owner, name):
    """Return the RNA property if it exists and is not deprecated in this Blender build."""
    prop = owner.bl_rna.properties.get(name)
    if prop is None or getattr(prop, "is_deprecated", False):
        return None
    return prop


def uses_nodes(owner):
    """True when a Material/World renders through its node tree.

    Blender 4.x honours `use_nodes`; Blender 5 always uses nodes, deprecates `use_nodes` and removes
    it in 6.0, so the flag is read only where it still means something.
    """
    if owner.node_tree is None:
        return False
    return _live_property(owner, "use_nodes") is None or bool(owner.use_nodes)


def ensure_nodes(owner):
    """Give a Material/World its node tree on every supported Blender version."""
    if _live_property(owner, "use_nodes") is not None and not owner.use_nodes:
        owner.use_nodes = True
