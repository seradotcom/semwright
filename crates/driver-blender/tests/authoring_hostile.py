"""Hostile native fixtures for Blender export preflight.

The harness deliberately injects state directly into a disposable factory-startup Blender.
Those writes are test setup, never attributed to Semwright authoring.
"""
import json
import sys
import tempfile
from pathlib import Path

import bpy

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "adapters" / "blender"))
from semwright_blender.commands import Commands  # noqa: E402
from semwright_blender.validation import CommandError, ensure_nodes  # noqa: E402


def reset():
    bpy.ops.wm.read_factory_settings(use_empty=True)


def mesh_object(collection, name="Subject"):
    mesh = bpy.data.meshes.new(name + "Mesh")
    mesh.from_pydata(
        [(-0.5, -0.5, 0), (0.5, -0.5, 0), (0.5, 0.5, 0), (-0.5, 0.5, 0)],
        [],
        [(0, 1, 2, 3)],
    )
    obj = bpy.data.objects.new(name, mesh)
    collection.objects.link(obj)
    return obj


def fixture():
    collection = bpy.data.collections.new("HostileExport")
    bpy.context.scene.collection.children.link(collection)
    return collection, mesh_object(collection)


def denied(calls, path, expected="PolicyDenied", animations=True, collection="HostileExport"):
    try:
        calls(
            "blender.export.glb",
            {"collection": collection, "path": path, "animations": animations},
        )
    except CommandError as error:
        assert error.code == expected, (path, error.code, expected)
        return
    raise AssertionError(f"hostile case exported unexpectedly: {path}")


def main():
    results = []
    with tempfile.TemporaryDirectory(prefix="semwright-hostile-export-") as work:
        # Native animation driver: exporter must not evaluate/implicitly trust it.
        reset()
        collection, obj = fixture()
        obj.driver_add("location", 0)
        calls = Commands(bpy, work)
        denied(calls, "driver.glb")
        results.append("active_driver_denied")

        # Constraint references an object outside the declared collection.
        reset()
        collection, obj = fixture()
        outside = bpy.data.objects.new("OutsideTarget", None)
        bpy.context.scene.collection.objects.link(outside)
        constraint = obj.constraints.new("COPY_LOCATION")
        constraint.target = outside
        calls = Commands(bpy, work)
        denied(calls, "external-constraint.glb")
        results.append("external_constraint_denied")

        # A supported modifier with an external pointer is still outside closure.
        reset()
        collection, obj = fixture()
        outside = bpy.data.objects.new("MirrorTarget", None)
        bpy.context.scene.collection.objects.link(outside)
        modifier = obj.modifiers.new("HostileMirror", "MIRROR")
        modifier.mirror_object = outside
        calls = Commands(bpy, work)
        denied(calls, "external-mirror.glb")
        results.append("external_modifier_dependency_denied")

        # ACTIONS export cannot silently inspect unrelated global Actions.
        reset()
        collection, obj = fixture()
        bpy.data.actions.new("UnrelatedAction")
        calls = Commands(bpy, work)
        denied(calls, "unrelated-action.glb", animations=True)
        results.append("unrelated_action_denied")

        # Unsupported material node graphs fail closed before native glTF export.
        reset()
        collection, obj = fixture()
        material = bpy.data.materials.new("UnsafeMaterial")
        ensure_nodes(material)
        script = material.node_tree.nodes.new("ShaderNodeScript")
        script.mode = "INTERNAL"
        obj.data.materials.append(material)
        calls = Commands(bpy, work)
        denied(calls, "script-shader.glb")
        results.append("script_shader_denied")

        # A texture outside the workspace is never embedded, whether the material is held by the
        # Mesh or by the Object itself.
        with tempfile.TemporaryDirectory(prefix="semwright-outside-") as elsewhere:
            for link in ("DATA", "OBJECT"):
                reset()
                collection, obj = fixture()
                obj.data.uv_layers.new()
                image = bpy.data.images.new("Private", 8, 8)
                image.filepath_raw = str(Path(elsewhere, "private.png"))
                image.file_format = "PNG"
                image.save()
                assert image.source == "FILE" and not image.packed_file
                material = bpy.data.materials.new("OutsideTexture")
                ensure_nodes(material)
                nodes = material.node_tree.nodes
                texture = nodes.new("ShaderNodeTexImage")
                texture.image = image
                shader = next(node for node in nodes if node.bl_idname == "ShaderNodeBsdfPrincipled")
                material.node_tree.links.new(texture.outputs["Color"], shader.inputs["Base Color"])
                obj.data.materials.append(None)
                obj.material_slots[0].link = link
                obj.material_slots[0].material = material
                calls = Commands(bpy, work)
                denied(calls, f"outside-texture-{link.lower()}.glb")
                results.append(f"outside_texture_{link.lower()}_slot_denied")

        # Collection instancers can expand effective membership outside selection.
        reset()
        collection, obj = fixture()
        instanced = bpy.data.collections.new("InstancedOutside")
        instancer = bpy.data.objects.new("Instancer", None)
        collection.objects.link(instancer)
        instancer.instance_type = "COLLECTION"
        instancer.instance_collection = instanced
        calls = Commands(bpy, work)
        denied(calls, "instancer.glb", expected="Unsupported")
        results.append("collection_instancer_denied")

        # Oversized collections are rejected before native exporter allocation.
        reset()
        collection, obj = fixture()
        for index in range(2048):
            collection.objects.link(bpy.data.objects.new(f"Extra{index:04d}", None))
        calls = Commands(bpy, work)
        denied(calls, "oversized.glb", expected="InvalidArgument")
        results.append("oversized_collection_denied")

        # A linked collection remains foreign even when its library file is in workspace.
        reset()
        source = bpy.data.collections.new("LinkedSource")
        bpy.context.scene.collection.children.link(source)
        mesh_object(source, "LinkedSubject")
        library_path = Path(work, "linked-source.blend")
        bpy.data.libraries.write(str(library_path), {source})
        reset()
        with bpy.data.libraries.load(str(library_path), link=True) as (available, loaded):
            assert "LinkedSource" in available.collections
            loaded.collections = ["LinkedSource"]
        linked = loaded.collections[0]
        assert linked.library is not None
        bpy.context.scene.collection.children.link(linked)
        calls = Commands(bpy, work)
        denied(calls, "linked.glb", collection="LinkedSource")
        results.append("linked_collection_denied")

        # Existing symbolic output cannot redirect the fixed artifact publication.
        reset()
        collection, obj = fixture()
        target = Path(work, "outside.glb")
        Path(work, "symbol.glb").symlink_to(target)
        calls = Commands(bpy, work)
        denied(calls, "symbol.glb")
        assert not target.exists()
        results.append("symbol_output_denied")

        leftovers = list(Path(work).glob(".semwright-export-*"))
        assert not leftovers, leftovers

    print(
        "BLENDER_AUTHORING_HOSTILE "
        + json.dumps(
            {
                "version": 1,
                "setup": "direct disposable Blender hostile injection",
                "product_under_test": "existing GLB exporter plus E dependency preflight",
                "results": results,
                "passed": len(results) == 11,
            },
            sort_keys=True,
        )
    )


if __name__ == "__main__":
    main()
