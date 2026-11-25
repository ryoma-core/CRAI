import argparse
import json
import math
import os
import sys

import bpy
from mathutils import Vector


EXPRESSIONS = {
    "Blink": {
        "keys": ("Blink_L", "Blink_R"),
        "group_tokens": ("blink_l", "blink_r"),
        "samples": ((1, 0.0), (4, 1.0), (8, 0.0)),
    },
    "Smile": {
        "keys": ("Smile",),
        "group_tokens": ("smile",),
        "samples": ((1, 0.0), (6, 1.0), (12, 0.0)),
    },
    "Angry": {
        "keys": ("Angry",),
        "group_tokens": ("angry", "brow_down"),
        "samples": ((1, 0.0), (6, 1.0), (12, 0.0)),
    },
    "Fear": {
        "keys": ("Fear",),
        "group_tokens": ("fear", "brow_up"),
        "samples": ((1, 0.0), (6, 1.0), (12, 0.0)),
    },
    "Jaw_Open": {
        "keys": ("Jaw_Open",),
        "group_tokens": ("jaw", "jaw_open"),
        "samples": ((1, 0.0), (6, 1.0), (12, 0.0)),
    },
}


def arguments():
    argv = sys.argv
    argv = argv[argv.index("--") + 1:] if "--" in argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", required=True)
    return parser.parse_args(argv)


def resolve_source(root, relative):
    root = os.path.realpath(root)
    source = os.path.realpath(os.path.join(root, relative))
    if os.path.commonpath([root, source]) != root:
        raise ValueError("source_blend must stay inside the registered Asset Project")
    if not os.path.isfile(source) or not source.lower().endswith(".blend"):
        raise ValueError("source_blend must be an existing project-relative .blend file")
    return source


def render_preview(output_path):
    meshes = [obj for obj in bpy.context.scene.objects if obj.type == "MESH"]
    if not meshes:
        raise RuntimeError("Facial animation source has no mesh to preview")
    corners = [obj.matrix_world @ Vector(corner) for obj in meshes for corner in obj.bound_box]
    center = sum(corners, Vector()) / len(corners)
    radius = max((corner - center).length for corner in corners) or 1.0
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_EEVEE_NEXT"
    scene.render.resolution_x = 640
    scene.render.resolution_y = 640
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.filepath = os.path.abspath(output_path)
    camera_data = bpy.data.cameras.new("CRAI_Face_Preview_Camera")
    camera = bpy.data.objects.new("CRAI_Face_Preview_Camera", camera_data)
    scene.collection.objects.link(camera)
    camera.location = center + Vector((radius * 2.2, -radius * 3.2, radius * 1.2))
    camera.rotation_euler = (center - camera.location).to_track_quat("-Z", "Y").to_euler()
    camera.data.lens = 55
    scene.camera = camera
    light_data = bpy.data.lights.new("CRAI_Face_Preview_Key", type="AREA")
    light = bpy.data.objects.new("CRAI_Face_Preview_Key", light_data)
    scene.collection.objects.link(light)
    light.location = center + Vector((radius, -radius * 2.0, radius * 2.5))
    light.data.energy = 900
    light.data.shape = "DISK"
    light.data.size = radius * 2.0
    bpy.context.view_layer.update()
    bpy.ops.render.render(write_still=True)
    scene.camera = None
    bpy.data.objects.remove(camera, do_unlink=True)
    bpy.data.objects.remove(light, do_unlink=True)


def normalized_group_names(obj):
    return {group.name.lower().replace("crai_face_", "").replace(" ", "_"): group
            for group in obj.vertex_groups}


def make_expression_key(mesh, key_name, group_names, expression):
    shape_keys = mesh.data.shape_keys
    if shape_keys and key_name in shape_keys.key_blocks:
        key = shape_keys.key_blocks[key_name]
        source = "existing"
    else:
        groups = normalized_group_names(mesh)
        group = next((groups[name] for name in group_names if name in groups), None)
        if group is None:
            return None, "missing_group"
        if shape_keys is None:
            mesh.shape_key_add(name="Basis", from_mix=False)
            shape_keys = mesh.data.shape_keys
        key = mesh.shape_key_add(name=key_name, from_mix=False)
        vectors = {
            "Blink_L": lambda co: Vector((0.0, 0.0, -0.025)),
            "Blink_R": lambda co: Vector((0.0, 0.0, -0.025)),
            "Smile": lambda co: Vector((0.018 if co.x >= 0 else -0.018, -0.004, 0.012)),
            "Angry": lambda co: Vector((-0.006 if co.x >= 0 else 0.006, 0.0, -0.012)),
            "Fear": lambda co: Vector((0.008 if co.x >= 0 else -0.008, 0.0, 0.018)),
            "Jaw_Open": lambda co: Vector((0.0, -0.012, -0.04)),
        }
        displacement = vectors[key_name]
        for vertex in mesh.data.vertices:
            try:
                weight = mesh.vertex_groups[group.index].weight(vertex.index)
            except (RuntimeError, IndexError):
                continue
            key.data[vertex.index].co = vertex.co + displacement(vertex.co) * weight
        source = "generated"
    basis = shape_keys.key_blocks.get("Basis") or shape_keys.key_blocks[0]
    max_delta = max(
        ((key.data[index].co - basis.data[index].co).length for index in range(len(mesh.data.vertices))),
        default=0.0,
    )
    if max_delta < 1e-5:
        return None, "zero_deformation"
    return key, source


def create_facial_control_rig(mesh, expression_keys):
    shape_keys = mesh.data.shape_keys
    if shape_keys is None:
        raise RuntimeError("Facial control rig requires shape keys")
    existing_control = bpy.data.objects.get("CRAI_FacialControls")
    if shape_keys.animation_data is not None:
        for fcurve in list(shape_keys.animation_data.drivers):
            targets = [
                target.id
                for variable in fcurve.driver.variables
                for target in variable.targets
            ]
            if any(target == existing_control for target in targets):
                shape_keys.driver_remove(fcurve.data_path)
    if existing_control is not None:
        bpy.data.objects.remove(existing_control, do_unlink=True)

    bounds = [Vector(corner) for corner in mesh.bound_box]
    center = sum(bounds, Vector()) / max(len(bounds), 1)
    control = bpy.data.objects.new("CRAI_FacialControls", None)
    control.empty_display_type = "SPHERE"
    control.empty_display_size = 0.18
    control.location = mesh.matrix_world @ center
    control["crai_facial_control_rig"] = True
    bpy.context.scene.collection.objects.link(control)

    properties = {}
    for expression, keys in expression_keys.items():
        for key in keys:
            property_name = "face_" + key.name.lower().replace(" ", "_")
            control[property_name] = 0.0
            fcurve = key.driver_add("value")
            driver = fcurve.driver
            driver.type = "SCRIPTED"
            variable = driver.variables.new()
            variable.name = "weight"
            variable.type = "SINGLE_PROP"
            variable.targets[0].id = control
            variable.targets[0].data_path = '["' + property_name + '"]'
            driver.expression = "min(max(weight, 0.0), 1.0)"
            fcurve.mute = True
            properties[key.name] = {
                "expression": expression,
                "property": property_name,
                "shape_key": key.name,
                "driver_muted": True,
            }
    return {
        "object": control.name,
        "properties": properties,
        "driver_count": len(properties),
        "drivers_muted_by_default": True,
    }


def main():
    with open(arguments().manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    relative = params.get("source_blend", "")
    if not isinstance(relative, str) or not relative.strip():
        raise ValueError("facial_animation requires source_blend")
    source_path = resolve_source(manifest["asset_project_root"], relative.strip())
    bpy.ops.wm.open_mainfile(filepath=source_path)

    mesh_name = params.get("face_mesh")
    candidates = [obj for obj in bpy.context.scene.objects if obj.type == "MESH"]
    if mesh_name:
        candidates = [obj for obj in candidates if obj.name == mesh_name]
    else:
        candidates.sort(key=lambda obj: (0 if any(token in obj.name.lower() for token in ("face", "head")) else 1, obj.name))
    if not candidates:
        raise RuntimeError("No facial mesh found; specify face_mesh in the job parameters")
    mesh = candidates[0]
    selected = params.get("expressions") or list(EXPRESSIONS)
    if not isinstance(selected, list) or not selected or len(selected) > len(EXPRESSIONS):
        raise ValueError("expressions must be a non-empty list of supported expression names")
    if any(name not in EXPRESSIONS for name in selected) or len(selected) != len(set(selected)):
        raise ValueError("expressions contains unsupported or duplicate names")

    key_data = mesh.data.shape_keys
    if key_data is None:
        mesh.shape_key_add(name="Basis", from_mix=False)
    key_data = mesh.data.shape_keys
    generated = []
    missing = []
    expression_keys = {}
    for expression in selected:
        keys = []
        for key_name in EXPRESSIONS[expression]["keys"]:
            group_names = {
                "Blink_L": ("blink_l", "blink_left"),
                "Blink_R": ("blink_r", "blink_right"),
            }.get(key_name, EXPRESSIONS[expression]["group_tokens"])
            key, source = make_expression_key(mesh, key_name, group_names, expression)
            if key is None:
                missing.append({"expression": expression, "required_key": key_name, "expected_vertex_groups": list(group_names)})
            else:
                keys.append(key)
                generated.append({"name": key.name, "source": source})
        expression_keys[expression] = keys
    if missing:
        raise RuntimeError("Facial mesh needs existing shape keys or CRAI facial vertex groups: " + json.dumps(missing))

    key_data.animation_data_create()
    previous_action = key_data.animation_data.action
    previous_slot = getattr(key_data.animation_data, "action_slot", None)
    if previous_action is not None and previous_action.name.startswith("CRAI_Face_"):
        previous_action = None
        key_data.animation_data.action = None
    for track in list(key_data.animation_data.nla_tracks):
        generated_track = any(
            strip.action is not None and strip.action.name.startswith("CRAI_Face_")
            for strip in track.strips
        )
        if generated_track:
            key_data.animation_data.nla_tracks.remove(track)
    for action in list(bpy.data.actions):
        if action.name.startswith("CRAI_Face_") and action.users == 0:
            bpy.data.actions.remove(action)
    for expression, keys in expression_keys.items():
        action = bpy.data.actions.new("CRAI_Face_" + expression)
        key_data.animation_data.action = action
        for frame, value in EXPRESSIONS[expression]["samples"]:
            bpy.context.scene.frame_set(frame)
            for key in keys:
                key.value = value
                key.keyframe_insert(data_path="value", frame=frame, group=key.name)
        track = key_data.animation_data.nla_tracks.new()
        track.name = "Face_" + expression
        strip = track.strips.new(track.name, 1, action)
        strip.blend_type = "REPLACE"
        strip.extrapolation = "NOTHING"
        key_data.animation_data.action = None
    if previous_action is not None:
        key_data.animation_data.action = previous_action
        if previous_slot is not None and hasattr(key_data.animation_data, "action_slot"):
            key_data.animation_data.action_slot = previous_slot

    scene = bpy.context.scene
    scene.render.fps = int(params.get("animation_fps", scene.render.fps))
    if scene.render.fps < 12 or scene.render.fps > 60:
        raise ValueError("animation_fps must be between 12 and 60")
    facial_control_rig = create_facial_control_rig(mesh, expression_keys)
    from asset_qa import action_fcurves, write_report
    report = write_report(manifest["output_qa"], require_rig=False, require_animation=False)
    facial_actions = [
        strip.action
        for track in key_data.animation_data.nla_tracks
        for strip in track.strips
        if strip.action is not None and strip.action.name.startswith("CRAI_Face_")
    ]
    facial_keyframes = sum(
        len(curve.keyframe_points)
        for action in facial_actions
        for curve in action_fcurves(action)
    )
    report["required_animation_clips"] = ["Face_" + name for name in selected]
    report["facial_control_rig"] = facial_control_rig
    morph_target_names = [
        key.name for key in key_data.key_blocks
        if key.name != "Basis"
    ]
    morph_target_indices = {
        name: index for index, name in enumerate(morph_target_names)
    }
    report["facial_animation"] = {
        "mesh": mesh.name,
        "morph_target_names": morph_target_names,
        "morph_target_indices": morph_target_indices,
        "expressions": selected,
        "shape_keys": generated,
        "action_count": len(facial_actions),
        "keyframe_count": facial_keyframes,
        "requires_artist_vertex_groups_for_generated_shapes": True,
        "source_blend": relative,
    }
    report["passed"] = report["passed"] and len(facial_actions) == len(selected) and facial_keyframes >= len(selected) * 3
    report["passed"] = report["passed"] and facial_control_rig["driver_count"] == len(generated)
    if not report["passed"]:
        raise RuntimeError("Facial animation QA failed: expected shape-key actions and keyframes were not produced")
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)

    render_preview(manifest["output_preview"])
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    bpy.ops.object.select_all(action="DESELECT")
    armatures = {
        modifier.object.name: modifier.object
        for modifier in mesh.modifiers
        if modifier.type == "ARMATURE" and modifier.object is not None
    }
    if mesh.parent is not None and mesh.parent.type == "ARMATURE":
        armatures[mesh.parent.name] = mesh.parent
    export_objects = {mesh.name: mesh}
    for obj in bpy.context.scene.objects:
        if obj.type != "MESH":
            continue
        if any(modifier.type == "ARMATURE" and modifier.object is not None and modifier.object.name in armatures for modifier in obj.modifiers):
            export_objects[obj.name] = obj
        current = obj
        while current.parent is not None:
            if current.parent.name in armatures:
                export_objects[obj.name] = obj
                break
            current = current.parent
    export_objects.update(armatures)
    for obj in export_objects.values():
        obj.select_set(True)
    bpy.context.view_layer.objects.active = mesh
    bpy.ops.export_scene.gltf(
        filepath=os.path.abspath(manifest["output_glb"]),
        export_format="GLB",
        use_selection=True,
        export_skins=True,
        export_morph=True,
        export_animations=True,
        export_animation_mode="NLA_TRACKS",
        export_yup=True,
        export_apply=False,
        export_cameras=False,
        export_lights=False,
    )
    print("CRAI_FACIAL_ANIMATION_RESULT " + json.dumps(report["facial_animation"]))


if __name__ == "__main__":
    main()
