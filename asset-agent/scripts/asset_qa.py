import json
import os
import bpy

def inspect_scene(require_rig=False, require_animation=False):
    meshes = [obj for obj in bpy.context.scene.objects if obj.type == "MESH"]
    armatures = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    triangle_count = 0
    uv_meshes = 0
    material_slots = 0
    weighted_meshes = 0
    issues = []
    for obj in meshes:
        if obj.data.polygons:
            triangle_count += sum(max(1, len(poly.vertices) - 2) for poly in obj.data.polygons)
        if len(obj.data.uv_layers) > 0:
            uv_meshes += 1
        material_slots += sum(1 for slot in obj.material_slots if slot.material is not None)
        if armatures and any(mod.type == "ARMATURE" and mod.object in armatures for mod in obj.modifiers):
            if len(obj.vertex_groups) > 0:
                weighted_meshes += 1
    valid_actions = [
        action for action in bpy.data.actions
        if action.frame_range[1] > action.frame_range[0]
        and any(len(curve.keyframe_points) > 0 for curve in action.fcurves)
    ]
    actions = [action.name for action in valid_actions]
    available_clip_names = {name.removeprefix("CRAI_") for name in actions}
    expected_clips = ("Idle", "Walk", "Run")
    missing_clips = [name for name in expected_clips if name not in available_clip_names] if require_animation else []
    if not meshes:
        issues.append({"severity": "error", "code": "no_meshes", "message": "No mesh objects were found."})
    if triangle_count <= 0:
        issues.append({"severity": "error", "code": "empty_geometry", "message": "Mesh geometry has no triangles."})
    if uv_meshes < len(meshes):
        issues.append({"severity": "warning", "code": "missing_uv", "message": "One or more mesh objects have no UV layer."})
    if material_slots == 0:
        issues.append({"severity": "warning", "code": "missing_material", "message": "No assigned material slots were found."})
    if require_rig and not armatures:
        issues.append({"severity": "error", "code": "missing_armature", "message": "Humanoid asset has no armature."})
    if require_rig and meshes and weighted_meshes == 0:
        issues.append({"severity": "error", "code": "missing_skin_weights", "message": "No mesh has both an armature modifier and vertex groups."})
    if require_animation and missing_clips:
        issues.append({
            "severity": "error",
            "code": "missing_required_animation_clips",
            "message": "Missing or empty required animation clips: " + ", ".join(missing_clips)
        })
    report = {
        "schema_version": 1,
        "blender_version": bpy.app.version_string,
        "mesh_count": len(meshes),
        "armature_count": len(armatures),
        "triangle_count": triangle_count,
        "uv_mesh_count": uv_meshes,
        "material_slot_count": material_slots,
        "weighted_mesh_count": weighted_meshes,
        "animation_actions": actions,
        "required_animation_clips": list(expected_clips) if require_animation else [],
        "missing_animation_clips": missing_clips,
        "issues": issues,
        "passed": not any(item["severity"] == "error" for item in issues),
        "scope": "structural_scene_checks_only_visual_quality_and_engine_import_not_evaluated"
    }
    return report

def write_report(path, require_rig=False, require_animation=False):
    report = inspect_scene(require_rig=require_rig, require_animation=require_animation)
    with open(os.path.abspath(path), "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)
    if not report["passed"]:
        raise RuntimeError("Asset structural QA failed: " + ", ".join(
            item["code"] for item in report["issues"] if item["severity"] == "error"
        ))
    print("CRAI_ASSET_QA " + json.dumps(report, ensure_ascii=False))
    return report
