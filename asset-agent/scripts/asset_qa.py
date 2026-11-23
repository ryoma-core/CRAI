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
    weighted_vertex_count = 0
    rigged_vertex_count = 0
    deform_group_count = 0
    issues = []
    for obj in meshes:
        if obj.data.polygons:
            triangle_count += sum(max(1, len(poly.vertices) - 2) for poly in obj.data.polygons)
        if len(obj.data.uv_layers) > 0:
            uv_meshes += 1
        material_slots += sum(1 for slot in obj.material_slots if slot.material is not None)

        # A vertex group existing is not proof of skinning: Blender exports can
        # contain empty groups, groups unrelated to the armature, or zero weights.
        bound_armature_modifiers = [
            modifier for modifier in obj.modifiers
            if modifier.type == "ARMATURE"
            and modifier.object is not None
            and modifier.object in armatures
        ]
        if bound_armature_modifiers:
            rigged_vertex_count += len(obj.data.vertices)
            deform_bone_names = set()
            for modifier in bound_armature_modifiers:
                armature_data = getattr(modifier.object, "data", None)
                if armature_data is not None:
                    deform_bone_names.update(
                        bone.name for bone in armature_data.bones if bone.use_deform
                    )
            deform_group_indices = {
                group.index for group in obj.vertex_groups
                if group.name in deform_bone_names
            }
            deform_group_count += len(deform_group_indices)
            mesh_weighted_vertices = sum(
                1 for vertex in obj.data.vertices
                if any(
                    assignment.group in deform_group_indices and assignment.weight > 0.0
                    for assignment in vertex.groups
                )
            )
            weighted_vertex_count += mesh_weighted_vertices
            if mesh_weighted_vertices > 0:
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
        issues.append({
            "severity": "error",
            "code": "missing_skin_weights",
            "message": "No mesh has vertices with positive weights assigned to deform bones through a valid armature modifier."
        })
    if require_rig and meshes and rigged_vertex_count == 0:
        issues.append({
            "severity": "error",
            "code": "missing_armature_binding",
            "message": "No mesh has an armature modifier bound to an armature in the scene."
        })
    if require_rig and rigged_vertex_count > weighted_vertex_count:
        issues.append({
            "severity": "warning",
            "code": "partially_unweighted_vertices",
            "message": f"{rigged_vertex_count - weighted_vertex_count} vertices on armature-bound meshes have no positive deform-bone weight."
        })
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
        "weighted_vertex_count": weighted_vertex_count,
        "rigged_vertex_count": rigged_vertex_count,
        "skin_weight_coverage": (
            round(weighted_vertex_count / rigged_vertex_count, 4)
            if rigged_vertex_count > 0 else 0.0
        ),
        "deform_group_count": deform_group_count,
        "animation_actions": actions,
        "required_animation_clips": list(expected_clips) if require_animation else [],
        "missing_animation_clips": missing_clips,
        "issues": issues,
        "passed": not any(item["severity"] == "error" for item in issues),
        "scope": "structural_scene_and_skin_weight_checks_only_visual_quality_and_engine_import_not_evaluated"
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
