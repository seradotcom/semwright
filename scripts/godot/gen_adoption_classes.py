#!/usr/bin/env python3
"""Regenerate crates/driver-godot/src/adoption_classes.rs from a Godot extension API dump.

Usage:
    godot --headless --dump-extension-api
    python3 scripts/godot/gen_adoption_classes.py extension_api.json crates/driver-godot/src/adoption_classes.rs
"""
import json, sys
api = json.load(open(sys.argv[1]))
ver = api["header"]
classes = {c["name"]: c.get("inherits", "") for c in api["classes"] if c["api_type"] == "core"}
def isa(n, b):
    while n:
        if n == b: return True
        n = classes.get(n)
    return False
keep = sorted(c for c in classes if isa(c, "Node") or isa(c, "Resource"))
out = ["// @generated from Godot's extension API (`godot --headless --dump-extension-api`).",
       f"// Godot {ver['version_major']}.{ver['version_minor']}.{ver['version_patch']}-{ver['version_status']}: engine (core API) classes derived from Node or Resource,",
       "// with their direct parent. Regenerate with scripts/godot/gen_adoption_classes.py when the",
       "// supported Godot version changes.",
       "",
       f"pub const GODOT_API_VERSION: &str = \"{ver['version_major']}.{ver['version_minor']}.{ver['version_patch']}\";",
       "",
       "/// Sorted by class name for binary search.",
       "pub const ENGINE_CLASSES: &[(&str, &str)] = &["]
for c in keep:
    out.append(f"    (\"{c}\", \"{classes[c]}\"),")
out.append("];")
open(sys.argv[2], "w").write("\n".join(out) + "\n")
print(len(keep))
