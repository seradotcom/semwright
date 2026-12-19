"""A small JSON Schema validator for tool input (the subset the driver descriptors use).

The Rust driver validates every request against its input schema before Blender sees it; the eval
harness does the same so a model gets the same InvalidArgument for a malformed call. Unknown
keywords are ignored, which only makes this validator more permissive than the driver's.
"""
from __future__ import annotations

import re


class SchemaError(ValueError):
    pass


def _type_ok(kind: str, value) -> bool:
    if kind == "object":
        return isinstance(value, dict)
    if kind == "array":
        return isinstance(value, list)
    if kind == "string":
        return isinstance(value, str)
    if kind == "boolean":
        return isinstance(value, bool)
    if kind == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if kind == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if kind == "null":
        return value is None
    return True


def validate(schema, value, path: str = "$") -> None:
    if schema is True or schema == {}:
        return
    if schema is False:
        raise SchemaError(f"{path} is not allowed")
    if "const" in schema and value != schema["const"]:
        raise SchemaError(f"{path} must be {schema['const']!r}")
    if "enum" in schema and value not in schema["enum"]:
        raise SchemaError(f"{path} must be one of {schema['enum']}")
    kind = schema.get("type")
    if kind is not None:
        kinds = kind if isinstance(kind, list) else [kind]
        if not any(_type_ok(item, value) for item in kinds):
            raise SchemaError(f"{path} must be {' or '.join(kinds)}")
    for keyword in ("oneOf", "anyOf"):
        if keyword in schema:
            matches = 0
            for option in schema[keyword]:
                try:
                    validate(option, value, path)
                    matches += 1
                except SchemaError:
                    pass
            if matches == 0 or (keyword == "oneOf" and matches > 1):
                raise SchemaError(f"{path} does not match {keyword}")
    if isinstance(value, str):
        if len(value) < schema.get("minLength", 0) or len(value) > schema.get("maxLength", 1 << 30):
            raise SchemaError(f"{path} has an invalid length")
        if "pattern" in schema and not re.search(schema["pattern"], value):
            raise SchemaError(f"{path} does not match {schema['pattern']}")
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if "minimum" in schema and value < schema["minimum"]:
            raise SchemaError(f"{path} is below {schema['minimum']}")
        if "maximum" in schema and value > schema["maximum"]:
            raise SchemaError(f"{path} is above {schema['maximum']}")
    if isinstance(value, list):
        if len(value) < schema.get("minItems", 0) or len(value) > schema.get("maxItems", 1 << 30):
            raise SchemaError(f"{path} has an invalid number of items")
        if isinstance(schema.get("items"), dict):
            for index, item in enumerate(value):
                validate(schema["items"], item, f"{path}[{index}]")
    if isinstance(value, dict):
        properties = schema.get("properties", {})
        for key in schema.get("required", []):
            if key not in value:
                raise SchemaError(f"{path}.{key} is required")
        for key, item in value.items():
            if key in properties:
                validate(properties[key], item, f"{path}.{key}")
            elif schema.get("additionalProperties") is False:
                raise SchemaError(f"{path}.{key} is not a known argument")
