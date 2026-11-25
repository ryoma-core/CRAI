import argparse
import json
import math
import os
import re
import sys

import bpy
from mathutils import Vector


def arguments():
    argv = sys.argv
    argv = argv[argv.index("--") + 1:] if "--" in argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", required=True)
    return parser.parse_args()


def resolve_source(root, relative):
    root = os.path.realpath(root)
    source = os.path.realpath(os.path.join(root, relative))
    if os.path.commonpath([root, source]) != root:
        raise ValueError("source_blend must stay inside the registered Asset Project")
    if not os.path.isfile(source) or not source.lower().endswith(".blend"):
        raise ValueError("source_blend must be an existing project-relative .blend file")
    return source


def triangles(obj):
    mesh = obj.data
    mesh.calc_loop_triangles()
    return len(mesh.loop_triangles)


def render_preview(output_path, objects):
    corners = [obj.matrix_world @ Vector(corner) for obj in objects for corner in obj.bound_box]
    if not corners:
        raise RuntimeError("LOD generation produced no mesh bounds")
    center = sum(corners, Vector()) / len(corners)
    radius = max((corner - center).length for corner in corners) or 1.0
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_EEVEE_NEXT"
    scene.render.resolution_x = 768
    scene.render.resolution_y = 512
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.filepath = os.path.abspath(output_path)
    camera_data = bpy.data.cameras.new("CRAI_LOD_Preview_Camera")
    camera = bpy.data.objects.new("CRAI_LOD_Preview_Camera", camera_data)
    scene.collection.objects.link(camera)
    camera.location = center + Vector((radius * 2.4, -radius * 3.4, radius * 1.8))
    camera.rotation_euler = (center - camera.location).to_track_quat("-Z", "Y").to_euler()
    camera.data.lens = 48
    scene.camera = camera
    light_data = bpy.data.lights.new("CRAI_LOD_Preview_Key", type="AREA")
    light = bpy.data.objects.new("CRAI_LOD_Preview_Key", light_data)
    scene.collection.objects.link(light)
    light.location = center + Vector((radius, -radius * 2.0, radius * 2.8))
    light.data.energy = 1400
    light.data.shape = "DISK"
    light.data.size = radius * 1.8
    bpy.context.view_layer.update()
    bpy.ops.render.render(write_still=True)
    scene.camera = None
    bpy.data.objects.remove(camera, do_unlink=True)
    bpy.data.objects.remove(light, do_unlink=True)


def main():
    with open(arguments().manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    relative = params.get("source_blend", "")
    if not isinstance(relative, str) or not relative.strip():
        raise ValueError("lod_generation requires source_blend")
    source = resolve_source(manifest["asset_project_root"], relative.strip())
    bpy.ops.wm.open_mainfile(filepath=source)
    if bpy.context.object is not None and bpy.context.object.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")

    requested = params.get("mesh_names") or []
    if not isinstance(requested, list) or len(requested) > 128 or any(not isinstance(name, str) for name in requested):
        raise ValueError("mesh_names must be an array of at most 128 mesh object names")
    source_meshes = [obj for obj in bpy.context.scene.objects if obj.type == "MESH" and (not requested or obj.name in requested)]
    if requested and len(source_meshes) != len(requested):
        raise ValueError("One or more mesh_names do not exist in the source .blend")
    if not source_meshes:
        raise RuntimeError("LOD generation requires at least one mesh object")

    ratios = params.get("lod_ratios", [1.0, 0.5, 0.25])
    distances = params.get("lod_distances", [0.0, 15.0, 35.0])
    if not isinstance(ratios, list) or not isinstance(distances, list) or len(ratios) != len(distances) or not 2 <= len(ratios) <= 4:
        raise ValueError("lod_ratios and lod_distances must be matching arrays with two to four levels")
    ratios = [float(value) for value in ratios]
    distances = [float(value) for value in distances]
    if any(not math.isfinite(value) or value <= 0.0 or value > 1.0 for value in ratios):
        raise ValueError("LOD ratios must be finite values in (0, 1]")
    if any(not math.isfinite(value) or value < 0.0 for value in distances):
        raise ValueError("LOD distances must be finite non-negative meters")
    if ratios[0] != 1.0 or any(ratios[i] >= ratios[i - 1] for i in range(1, len(ratios))):
        raise ValueError("LOD ratios must start at 1.0 and strictly decrease")
    if distances[0] != 0.0 or any(distances[i] <= distances[i - 1] for i in range(1, len(distances))):
        raise ValueError("LOD distances must start at 0 and strictly increase")

    drop_shape_keys = params.get("drop_shape_keys_for_lod", False) is True
    manifest_entries = []
    generated = []
    for source_index, source_obj in enumerate(source_meshes):
        if source_obj.data.shape_keys and not drop_shape_keys:
            raise RuntimeError("Mesh " + source_obj.name + " has shape keys; set drop_shape_keys_for_lod=true to create static LOD copies without morph targets")
        group = str(source_index) + "_" + (re.sub(r"[^A-Za-z0-9_]+", "_", source_obj.name).strip("_")[:44] or "Mesh")
        previous_triangles = None
        for level, ratio in enumerate(ratios):
            duplicate = source_obj.copy()
            duplicate.data = source_obj.data.copy()
            bpy.context.scene.collection.objects.link(duplicate)
            duplicate.name = "CRAI_LOD" + str(level) + "_D" + str(round(distances[level] * 100.0)) + "__" + group
            duplicate.data.name = duplicate.name + "_Mesh"
            if duplicate.data.shape_keys and drop_shape_keys:
                duplicate.shape_key_clear()
            if level > 0:
                modifier = duplicate.modifiers.new("CRAI_LOD_Decimate", "DECIMATE")
                modifier.decimate_type = "COLLAPSE"
                modifier.ratio = ratio
                modifier.use_collapse_triangulate = True
                armature_modifiers = [
                    (item, item.show_viewport, item.show_render)
                    for item in duplicate.modifiers if item.type == "ARMATURE"
                ]
                for item, _, _ in armature_modifiers:
                    item.show_viewport = False
                    item.show_render = False
                bpy.context.view_layer.objects.active = duplicate
                bpy.ops.object.select_all(action="DESELECT")
                duplicate.select_set(True)
                try:
                    bpy.ops.object.modifier_apply(modifier=modifier.name)
                finally:
                    for item, show_viewport, show_render in armature_modifiers:
                        item.show_viewport = show_viewport
                        item.show_render = show_render
            triangle_count = triangles(duplicate)
            if triangle_count <= 0:
                raise RuntimeError("LOD " + str(level) + " for " + source_obj.name + " has no triangles")
            if previous_triangles is not None and triangle_count > previous_triangles:
                raise RuntimeError("LOD triangle count increased unexpectedly for " + source_obj.name)
            previous_triangles = triangle_count
            duplicate["crai_lod_group"] = group
            duplicate["crai_lod_level"] = level
            duplicate["crai_lod_min_distance"] = distances[level]
            duplicate["crai_lod_ratio"] = ratio
            generated.append(duplicate)
            manifest_entries.append({
                "entity": duplicate.name,
                "source_mesh": source_obj.name,
                "group": group,
                "level": level,
                "min_distance": distances[level],
                "ratio": ratio,
                "triangle_count": triangle_count,
                "shape_keys_dropped": bool(source_obj.data.shape_keys and drop_shape_keys),
            })

    from asset_quality_metrics import lod_triangle_metrics
    from asset_qa import write_report
    report = write_report(manifest["output_qa"], require_rig=False, require_animation=False)
    triangle_quality = lod_triangle_metrics(manifest_entries)
    if any(not item["within_requested_ratio_tolerance"] for item in triangle_quality):
        report["issues"].append({
            "severity": "warning",
            "code": "lod_triangle_reduction_below_target",
            "message": "One or more generated LOD levels retain more triangles than the requested ratio plus 0.15 tolerance."
        })
    report["lod_pipeline"] = {
        "triangle_quality": triangle_quality,
        "source_blend": relative,
        "source_mesh_count": len(source_meshes),
        "generated_lod_mesh_count": len(generated),
        "levels": len(ratios),
        "ratios": ratios,
        "distances": distances,
        "entries": manifest_entries,
        "runtime_grouping": "CRAI_LOD<level>_D<distance_centimeters>__<mesh-group>",
    }
    groups = {}
    for entry in manifest_entries:
        groups.setdefault(entry["group"], []).append(entry)
    ordered = all(
        [entry["level"] for entry in sorted(entries, key=lambda value: value["level"])] == list(range(len(ratios)))
        and all(sorted(entries, key=lambda value: value["level"])[i]["triangle_count"] >=
                sorted(entries, key=lambda value: value["level"])[i + 1]["triangle_count"]
                for i in range(len(ratios) - 1))
        for entries in groups.values()
    )
    report["passed"] = report["passed"] and len(generated) == len(source_meshes) * len(ratios) and ordered
    report["passed"] = report["passed"] and all(entry["triangle_count"] > 0 for entry in manifest_entries)
    if not report["passed"]:
        raise RuntimeError("LOD QA failed: generated levels are incomplete or triangle counts are not monotonic")
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)

    lod_manifest_path = os.path.join(os.path.dirname(os.path.abspath(manifest["output_qa"])), "lod-manifest.json")
    with open(lod_manifest_path, "w", encoding="utf-8") as handle:
        json.dump(report["lod_pipeline"], handle, ensure_ascii=False, indent=2)
    render_preview(manifest["output_preview"], generated)
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    bpy.ops.object.select_all(action="DESELECT")
    export_objects = {obj.name: obj for obj in generated}
    for obj in generated:
        for modifier in obj.modifiers:
            if modifier.type == "ARMATURE" and modifier.object is not None:
                export_objects[modifier.object.name] = modifier.object
        if obj.parent is not None and obj.parent.type == "ARMATURE":
            export_objects[obj.parent.name] = obj.parent
    for obj in export_objects.values():
        obj.select_set(True)
    bpy.context.view_layer.objects.active = generated[0]
    bpy.ops.export_scene.gltf(
        filepath=os.path.abspath(manifest["output_glb"]),
        export_format="GLB",
        use_selection=True,
        export_skins=True,
        export_animations=True,
        export_animation_mode="NLA_TRACKS",
        export_anim_slide_to_zero=True,
        export_reset_pose_bones=True,
        export_rest_position_armature=True,
        export_yup=True,
        export_apply=False,
        export_cameras=False,
        export_lights=False,
    )
    print("CRAI_LOD_RESULT " + json.dumps({
        "generated_meshes": len(generated),
        "groups": len(groups),
        "levels": len(ratios),
        "manifest": lod_manifest_path,
    }))


if __name__ == "__main__":
    main()
