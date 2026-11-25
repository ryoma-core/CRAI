import argparse
import json
import math
import os
import re
import sys

import bpy
from mathutils import Matrix, Vector
from asset_qa import action_fcurves


SUPPORTED_CLIPS = {
    "Idle", "Walk", "Run", "Jump", "Attack", "Hit", "Death",
    "Attack_1", "Attack_2", "Attack_3",
    "Hit_Front", "Hit_Back", "Hit_Left", "Hit_Right",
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


def canonical_bone_name(value):
    name = value.lower()
    side = None
    if "left" in name or name.endswith((".l", "_l", "-l")):
        side = "left"
    elif "right" in name or name.endswith((".r", "_r", "-r")):
        side = "right"
    for prefix in ("mixamorig:", "mixamorig_", "armature|", "bip001 ", "bip001_"):
        name = name.replace(prefix, "")
    name = re.sub(r"(^|[._ -])(left|right|l|r)(?=$|[._ -])", "", name)
    canonical = re.sub(r"[^a-z0-9]", "", name)
    aliases = {
        "upleg": "thigh", "upperleg": "thigh", "thigh": "thigh",
        "leg": "calf", "lowerleg": "calf", "leglower": "calf",
        "calf": "calf", "shin": "calf",
        "upperarm": "upperarm", "uparm": "upperarm", "arm": "upperarm",
        "lowerarm": "forearm", "armlower": "forearm", "forearm": "forearm",
        "ankle": "foot", "foot": "foot",
        "wrist": "hand", "hand": "hand",
        "hips": "hips", "pelvis": "hips",
    }
    canonical = aliases.get(canonical, canonical)
    canonical = re.sub(r"([a-z]+)0+(\d+)$", r"\1\2", canonical)
    return canonical + (side or "")


def choose_armature(name, armatures, label):
    if name:
        matches = [obj for obj in armatures if obj.name == name]
        if matches:
            return matches[0]
        raise ValueError(label + " armature was not found: " + name)
    if len(armatures) < 2:
        raise RuntimeError("Retargeting requires source and target armatures in source_blend")
    return armatures[0]


def make_bone_map(source, target, explicit):
    source_bones = {bone.name: bone for bone in source.data.bones}
    target_bones = {bone.name: bone for bone in target.data.bones}
    mapping = {}
    for source_name, target_name in explicit.items():
        if source_name not in source_bones or target_name not in target_bones:
            raise ValueError("bone_map references a missing source or target bone: " + source_name + " -> " + target_name)
        mapping[source_name] = target_name
    target_by_canonical = {}
    for name in target_bones:
        target_by_canonical.setdefault(canonical_bone_name(name), []).append(name)
    for source_name in source_bones:
        if source_name in mapping:
            continue
        candidates = target_by_canonical.get(canonical_bone_name(source_name), [])
        if len(candidates) == 1:
            mapping[source_name] = candidates[0]
    if len(mapping) < 5:
        raise RuntimeError("Retargeting found fewer than five unambiguous bone pairs; provide an explicit bone_map")
    source_roles = [name.lower() for name in mapping]
    if not any(any(token in name for token in ("hip", "pelvis", "root")) for name in source_roles):
        raise RuntimeError("Retargeting requires a mapped root/hips/pelvis bone")
    return mapping


def clip_name_from_action(action):
    name = action.name.removeprefix("CRAI_")
    if name in SUPPORTED_CLIPS:
        return name
    for supported in sorted(SUPPORTED_CLIPS, key=len, reverse=True):
        if name.lower() == supported.lower():
            return supported
    return re.sub(r"[^A-Za-z0-9_]+", "_", name).strip("_")[:48] or "Retargeted"


def bone_side(value):
    name = value.lower()
    if "left" in name or name.endswith((".l", "_l", "-l")):
        return "L"
    if "right" in name or name.endswith((".r", "_r", "-r")):
        return "R"
    return None


def add_ik_authoring_controls(armature, params):
    controls = []
    pose_bones = list(armature.pose.bones)
    explicit_chains = params.get("ik_chain_map") or []
    if explicit_chains:
        for entry in explicit_chains:
            if not isinstance(entry, dict):
                raise ValueError("ik_chain_map entries must be objects")
            chain_name = entry.get("chain_bone")
            end_name = entry.get("end_bone")
            if not isinstance(chain_name, str) or not isinstance(end_name, str):
                raise ValueError("ik_chain_map requires chain_bone and end_bone names")
            lower = armature.pose.bones.get(chain_name)
            end = armature.pose.bones.get(end_name)
            if lower is None or end is None:
                raise ValueError("IK chain references an unknown bone: " + chain_name + " -> " + end_name)
            side = entry.get("side")
            if side not in (None, "L", "R"):
                raise ValueError("IK chain side must be L, R, or omitted")
            chain_count = int(entry.get("chain_count", 2))
            if chain_count < 1 or chain_count > 4:
                raise ValueError("IK chain_count must be between 1 and 4")
            control_name = entry.get("name") or ("CRAI_IK_" + (side or lower.name))
            control = bpy.data.objects.new(control_name, None)
            control.empty_display_type = "SPHERE"
            control.empty_display_size = 0.10
            bpy.context.scene.collection.objects.link(control)
            control.location = armature.matrix_world @ end.matrix.translation
            constraint = lower.constraints.new("IK")
            constraint.name = control_name + "_Constraint"
            constraint.target = control
            constraint.chain_count = chain_count
            constraint.use_tail = True
            constraint.mute = True
            control["crai_ik_chain_end"] = end.name
            controls.append({
                "control": control.name,
                "chain_root": lower.name,
                "chain_end": end.name,
                "side": side,
                "chain_count": chain_count,
                "enabled_by_default": False,
            })
        return controls
    normalized = {
        bone.name: canonical_bone_name(bone.name).replace("left", "").replace("right", "")
        for bone in pose_bones
    }
    patterns = (
        ("LEG", ("shin", "calf", "lowerleg", "leglower", "leg"), ("foot", "ankle"), ("upleg", "thigh", "upper")),
        ("ARM", ("forearm", "lowerarm", "armlower"), ("hand", "wrist"), ("upperarm", "uparm")),
    )
    for kind, lower_tokens, end_tokens, excluded in patterns:
        lower_bones = []
        for bone in pose_bones:
            name = normalized[bone.name]
            if any(token in name for token in excluded):
                continue
            if any(token in name for token in lower_tokens):
                if kind == "LEG" and name in ("leg", "lowerleg", "shin", "calf"):
                    lower_bones.append(bone)
                elif kind == "ARM" and any(token in name for token in ("forearm", "lowerarm")):
                    lower_bones.append(bone)
        for lower in lower_bones:
            side = bone_side(lower.name)
            end = next((bone for bone in pose_bones
                        if any(token in normalized[bone.name] for token in end_tokens)
                        and (side is None or bone_side(bone.name) in (None, side))), None)
            if end is None:
                continue
            control_name = "CRAI_IK_" + kind + (("_" + side) if side else "_" + lower.name)
            control = bpy.data.objects.new(control_name, None)
            control.empty_display_type = "SPHERE"
            control.empty_display_size = 0.10
            bpy.context.scene.collection.objects.link(control)
            control.location = armature.matrix_world @ end.matrix.translation
            constraint = lower.constraints.new("IK")
            constraint.name = control_name + "_Constraint"
            constraint.target = control
            constraint.chain_count = 2
            constraint.use_tail = True
            constraint.mute = True
            control["crai_ik_chain_end"] = end.name
            controls.append({
                "control": control.name,
                "chain_root": lower.name,
                "chain_end": end.name,
                "side": side,
                "enabled_by_default": False,
            })
    return controls

def render_preview(output_path, target):
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_EEVEE_NEXT"
    scene.render.resolution_x = 640
    scene.render.resolution_y = 640
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.filepath = os.path.abspath(output_path)
    camera_data = bpy.data.cameras.new("CRAI_Retarget_Preview_Camera")
    camera = bpy.data.objects.new("CRAI_Retarget_Preview_Camera", camera_data)
    scene.collection.objects.link(camera)
    camera.location = (4.2, -6.0, target[2] + 2.2)
    camera.rotation_euler = (Vector(target) - Vector(camera.location)).to_track_quat("-Z", "Y").to_euler()
    camera.data.lens = 52
    scene.camera = camera
    light_data = bpy.data.lights.new("CRAI_Retarget_Preview_Key", type="AREA")
    light = bpy.data.objects.new("CRAI_Retarget_Preview_Key", light_data)
    scene.collection.objects.link(light)
    light.location = (1.5, -3.0, target[2] + 4.0)
    light.data.energy = 850
    light.data.shape = "DISK"
    light.data.size = 5
    bpy.context.view_layer.update()
    bpy.ops.render.render(write_still=True)
    scene.camera = None
    bpy.data.objects.remove(camera, do_unlink=True)
    bpy.data.objects.remove(light, do_unlink=True)


def clear_previous_retarget(target):
    for pose_bone in target.pose.bones:
        for constraint in list(pose_bone.constraints):
            if constraint.name.startswith(("CRAI_IK_", "CRAI_FootLock_")):
                pose_bone.constraints.remove(constraint)
    for obj in list(bpy.data.objects):
        if obj.name.startswith(("CRAI_IK_", "CRAI_FootLock_", "CRAI_FootPole_")):
            bpy.data.objects.remove(obj, do_unlink=True)
    target_data = target.animation_data_create()
    for track in list(target_data.nla_tracks):
        if any(strip.action is not None and strip.action.name.startswith("CRAI_Retarget_") for strip in track.strips):
            target_data.nla_tracks.remove(track)
    if target_data.action is not None and target_data.action.name.startswith("CRAI_Retarget_"):
        target_data.action = None
    for obj in list(bpy.data.objects):
        if obj.name.startswith("CRAI_RootMotion"):
            if target.parent == obj:
                target_world = target.matrix_world.copy()
                target.parent = obj.parent
                target.matrix_world = target_world
            if obj.animation_data is not None:
                for track in list(obj.animation_data.nla_tracks):
                    obj.animation_data.nla_tracks.remove(track)
                obj.animation_data_clear()
            bpy.data.objects.remove(obj, do_unlink=True)
    for action in list(bpy.data.actions):
        if action.name.startswith(("CRAI_Retarget_", "CRAI_FootLock_")) and action.users == 0:
            bpy.data.actions.remove(action)


def create_root_motion_object():
    obj = bpy.data.objects.new("CRAI_RootMotion", None)
    obj.empty_display_type = "ARROWS"
    obj.empty_display_size = 0.35
    bpy.context.scene.collection.objects.link(obj)
    return obj


def find_foot_pairs(source, target, mapping):
    pairs = []
    for source_name, target_name in mapping.items():
        lowered = source_name.lower()
        if not any(token in lowered for token in ("foot", "ankle")):
            continue
        source_bone = source.pose.bones.get(source_name)
        target_bone = target.pose.bones.get(target_name)
        if source_bone is None or target_bone is None or target_bone.parent is None:
            continue
        side = bone_side(source_name) or bone_side(target_name) or str(len(pairs))
        pairs.append((source_name, target_name, side))
    return pairs


def sample_foot_contact_frames(source, foot_pairs, frame_start, frame_end, fps):
    scene = bpy.context.scene
    positions = {source_name: [] for source_name, _, _ in foot_pairs}
    for frame in range(frame_start, frame_end + 1):
        scene.frame_set(frame)
        bpy.context.view_layer.update()
        for source_name, _, _ in foot_pairs:
            world_position = source.matrix_world @ source.pose.bones[source_name].matrix.translation
            positions[source_name].append(
                (float(world_position.x), float(world_position.y), float(world_position.z))
            )
    contacts = {}
    for source_name, samples in positions.items():
        ground_z = min(sample[2] for sample in samples)
        flags = []
        for index, sample in enumerate(samples):
            previous = samples[max(0, index - 1)]
            following = samples[min(len(samples) - 1, index + 1)]
            vertical_speed = max(
                abs(sample[2] - previous[2]),
                abs(following[2] - sample[2]),
            ) * fps
            flags.append(sample[2] <= ground_z + 0.08 and vertical_speed <= 0.15)
        contacts[source_name] = flags
    return contacts


def create_foot_lock_controls(target, pairs):
    controls = []
    for source_name, target_name, side in pairs:
        target_foot = target.pose.bones[target_name]
        control_name = "CRAI_FootLock_" + side
        control = bpy.data.objects.new(control_name, None)
        control.empty_display_type = "SPHERE"
        control.empty_display_size = 0.08
        control.location = target.matrix_world @ target_foot.matrix.translation
        bpy.context.scene.collection.objects.link(control)

        lower_leg = target_foot.parent
        upper_leg = lower_leg.parent if lower_leg is not None else None
        pole = None
        if lower_leg is not None and upper_leg is not None:
            hip_world = target.matrix_world @ upper_leg.matrix.translation
            knee_world = target.matrix_world @ lower_leg.matrix.translation
            ankle_world = target.matrix_world @ target_foot.matrix.translation
            axis = ankle_world - hip_world
            if axis.length > 1e-6:
                axis.normalize()
                knee_offset = knee_world - hip_world
                perpendicular = knee_offset - axis * knee_offset.dot(axis)
                if perpendicular.length <= 1e-6:
                    perpendicular = axis.cross(Vector((0.0, 1.0, 0.0)))
                    if perpendicular.length <= 1e-6:
                        perpendicular = axis.cross(Vector((1.0, 0.0, 0.0)))
                perpendicular.normalize()
                pole_distance = max((knee_world - hip_world).length, (ankle_world - knee_world).length, 0.1) * 0.75
                pole = bpy.data.objects.new("CRAI_FootPole_" + side, None)
                pole.empty_display_type = "CIRCLE"
                pole.empty_display_size = 0.07
                bpy.context.scene.collection.objects.link(pole)
                pole.parent = target
                pole.location = target.matrix_world.inverted_safe() @ (knee_world + perpendicular * pole_distance)
        constraint = target_foot.constraints.new("IK")
        constraint.name = control_name + "_IK"
        constraint.target = control
        constraint.pole_target = pole
        constraint.chain_count = 3
        constraint.use_tail = False
        constraint.use_stretch = False
        constraint.influence = 0.0
        controls.append({
            "source_bone": source_name,
            "target_bone": target_name,
            "side": side,
            "object": control,
            "pole": pole,
            "constraint": constraint,
        })
    return controls


def bake_pose_action(armature, frame_start, frame_end):
    if bpy.context.object is not None and bpy.context.object.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    bpy.ops.object.select_all(action="DESELECT")
    armature.select_set(True)
    bpy.context.view_layer.objects.active = armature
    bpy.ops.object.mode_set(mode="POSE")
    for bone in armature.data.bones:
        bone.select = True
    result = bpy.ops.nla.bake(
        frame_start=frame_start,
        frame_end=frame_end,
        step=1,
        only_selected=False,
        visual_keying=True,
        clear_constraints=False,
        use_current_action=True,
        clean_curves=True,
        bake_types={"POSE"},
        channel_types={"LOCATION", "ROTATION", "SCALE", "BBONE"},
    )
    bpy.ops.object.mode_set(mode="OBJECT")
    if "FINISHED" not in result:
        raise RuntimeError("Blender visual IK bake did not finish for the retargeted Action")


def main():
    with open(arguments().manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    relative = params.get("source_blend", "")
    if not isinstance(relative, str) or not relative.strip():
        raise ValueError("rig_retargeting requires source_blend")
    source_path = resolve_source(manifest["asset_project_root"], relative.strip())
    bpy.ops.wm.open_mainfile(filepath=source_path)

    armatures = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    source = choose_armature(params.get("source_armature"), armatures, "Source")
    target_candidates = [obj for obj in armatures if obj != source]
    if params.get("target_armature"):
        target = choose_armature(params.get("target_armature"), armatures, "Target")
        if target == source:
            raise ValueError("Source and target armatures must be different")
    else:
        if not target_candidates:
            raise RuntimeError("No target armature found; source_blend must contain both rigs")
        target = target_candidates[0]

    explicit_map = params.get("bone_map") or {}
    if not isinstance(explicit_map, dict) or len(explicit_map) > 256:
        raise ValueError("bone_map must be an object containing at most 256 source-to-target bone names")
    mapping = make_bone_map(source, target, explicit_map)

    source_data = source.animation_data
    if source_data is None:
        raise RuntimeError("Source armature has no animation data")
    previous_source_action = source_data.action
    previous_source_slot = getattr(source_data, "action_slot", None)
    actions = []
    if source_data.action is not None:
        actions.append(source_data.action)
    for track in source_data.nla_tracks:
        for strip in track.strips:
            if strip.action is not None and strip.action not in actions:
                actions.append(strip.action)
    requested = params.get("clip_names") or []
    if not isinstance(requested, list) or any(not isinstance(name, str) for name in requested):
        raise ValueError("clip_names must be an array of action names")
    if len(requested) > 32:
        raise ValueError("At most 32 source actions can be retargeted in one job")
    if requested:
        actions = [action for action in actions if action.name in requested or action.name.removeprefix("CRAI_") in requested]
    actions = [action for action in actions if action_has_animation(action)]
    if not actions:
        raise RuntimeError("No source animation Actions were selected for retargeting")

    scene = bpy.context.scene
    fps = int(params.get("animation_fps", scene.render.fps))
    if fps < 12 or fps > 60:
        raise ValueError("animation_fps must be between 12 and 60")
    scene.render.fps = fps
    root_motion_policy = params.get("root_motion", "in_place")
    if root_motion_policy not in ("in_place", "preserve", "extract"):
        raise ValueError("root_motion must be in_place, preserve, or extract")
    foot_lock_enabled = params.get("foot_lock", True)
    if not isinstance(foot_lock_enabled, bool):
        raise ValueError("foot_lock must be a boolean")
    foot_pairs = find_foot_pairs(source, target, mapping) if foot_lock_enabled else []
    if foot_lock_enabled and any(clip_name_from_action(action) in ("Walk", "Run") for action in actions) and not foot_pairs:
        raise RuntimeError("Foot locking was requested but no mapped source/target foot or ankle bones were found")
    clear_previous_retarget(target)
    target_data = target.animation_data_create()
    previous_target_action = target_data.action
    previous_target_slot = getattr(target_data, "action_slot", None)
    source_track_mutes = [(track, track.mute) for track in source_data.nla_tracks]
    target_track_mutes = [(track, track.mute) for track in target_data.nla_tracks]
    for track, _ in source_track_mutes + target_track_mutes:
        track.mute = True
    target_data.action = None
    foot_lock_controls = create_foot_lock_controls(target, foot_pairs)
    target_base_world = target.matrix_world.copy()
    root_motion = create_root_motion_object() if root_motion_policy == "extract" else None
    root_motion_base_location = None
    if root_motion is not None:
        root_motion.parent = target.parent
        root_motion.matrix_world = target_base_world
        root_motion_base_location = root_motion.location.copy()
        target.parent = root_motion
        target.matrix_parent_inverse = root_motion.matrix_world.inverted_safe()
        target.matrix_basis = target_base_world
        bpy.context.view_layer.update()
    created = []
    root_motion_records = []
    original_frame = scene.frame_current
    try:
        for source_action in actions:
            clip_name = clip_name_from_action(source_action)
            for control_info in foot_lock_controls:
                control_info["constraint"].mute = clip_name not in ("Walk", "Run")
                control_info["constraint"].influence = 0.0
                control_info["contact_active"] = False
                control_info.pop("anchor", None)
            if clip_name in created:
                raise RuntimeError("Multiple source Actions resolve to the same GLB clip name: " + clip_name)
            start = int(math.floor(source_action.frame_range[0]))
            end = int(math.ceil(source_action.frame_range[1]))
            if end <= start or end - start > 6000:
                raise RuntimeError("Source action has an invalid or excessive frame range: " + source_action.name)
            source_data.action = source_action
            if hasattr(source_data, "action_slot") and hasattr(source_action, "slots") and len(source_action.slots):
                matching = next((slot for slot in source_action.slots if slot.identifier == getattr(source_data.action_slot, "identifier", None)), None)
                if matching is not None:
                    source_data.action_slot = matching
                elif len(source_action.slots) == 1:
                    source_data.action_slot = source_action.slots[0]

            foot_contact_frames = (
                sample_foot_contact_frames(source, foot_pairs, start, end, scene.render.fps / max(scene.render.fps_base, 1e-6))
                if foot_lock_controls and clip_name in ("Walk", "Run") else {}
            )
            target_action = bpy.data.actions.new("CRAI_Retarget_" + clip_name)
            target_data.action = target_action
            root_action = bpy.data.actions.new("CRAI_Retarget_" + clip_name + "_RootMotion") if root_motion else None
            if root_motion:
                root_motion.animation_data_create().action = root_action
            root_reference = None
            for frame in range(start, end + 1):
                scene.frame_set(frame)
                bpy.context.view_layer.update()
                root_source_name = next((name for name in mapping if any(token in name.lower() for token in ("root", "hips", "pelvis"))), None)
                root_delta = Vector((0.0, 0.0, 0.0))
                root_delta_target = Vector((0.0, 0.0, 0.0))
                root_delta_world = Vector((0.0, 0.0, 0.0))
                if root_source_name:
                    root_pose = source.pose.bones[root_source_name].matrix
                    if root_reference is None:
                        root_reference = root_pose.translation.copy()
                    root_delta = root_pose.translation - root_reference
                    root_delta_world = source.matrix_world.to_3x3() @ root_delta
                    root_delta_target = target_base_world.inverted_safe().to_3x3() @ root_delta_world
                if root_motion is not None:
                    parent_world = root_motion.parent.matrix_world if root_motion.parent is not None else Matrix.Identity(4)
                    root_delta_parent = parent_world.inverted_safe().to_3x3() @ root_delta_world
                    root_motion.location = root_motion_base_location + root_delta_parent
                    root_motion.keyframe_insert(data_path="location", frame=frame, group="RootMotion")
                    root_motion_records.append({
                        "clip": clip_name,
                        "frame": frame,
                        "translation": [round(float(v), 6) for v in root_delta_world],
                    })
                    bpy.context.view_layer.update()
                for source_name, target_name in mapping.items():
                    source_pose = source.pose.bones[source_name]
                    target_pose = target.pose.bones[target_name]
                    source_rest_world = source.matrix_world @ source.data.bones[source_name].matrix_local
                    source_pose_world = source.matrix_world @ source_pose.matrix
                    target_rest_world = target_base_world @ target.data.bones[target_name].matrix_local
                    source_rest_delta = source_rest_world.inverted_safe() @ source_pose_world
                    target_pose_world = target_rest_world @ source_rest_delta
                    retargeted_matrix = target_base_world.inverted_safe() @ target_pose_world
                    if root_motion_policy in ("in_place", "extract") and source_name == root_source_name:
                        retargeted_matrix.translation -= root_delta_target
                    target_pose.rotation_mode = "QUATERNION"
                    target_pose.matrix = retargeted_matrix
                bpy.context.view_layer.update()
                if foot_lock_controls and clip_name in ("Walk", "Run"):
                    for control_info in foot_lock_controls:
                        contact = foot_contact_frames[control_info["source_bone"]][frame - start]
                        target_foot_world = target.matrix_world @ target.pose.bones[control_info["target_bone"]].matrix.translation
                        if contact and not control_info.get("contact_active", False):
                            control_info["anchor"] = target_foot_world.copy()
                        control_info["contact_active"] = contact
                        control = control_info["object"]
                        control.location = control_info["anchor"] if contact and "anchor" in control_info else target_foot_world
                        control_info["constraint"].influence = 1.0 if contact else 0.0
                        control.keyframe_insert(data_path="location", frame=frame, group="FootLock")
                        control_info["constraint"].keyframe_insert(data_path="influence", frame=frame, group="FootLock")
                    bpy.context.view_layer.update()
                for target_name in mapping.values():
                    pose = target.pose.bones[target_name]
                    pose.keyframe_insert(data_path="location", frame=frame, group=target_name)
                    pose.keyframe_insert(data_path="rotation_quaternion", frame=frame, group=target_name)
                    pose.keyframe_insert(data_path="scale", frame=frame, group=target_name)

            if foot_lock_controls and clip_name in ("Walk", "Run"):
                bake_pose_action(target, start, end)
                for control_info in foot_lock_controls:
                    control_info["constraint"].mute = True
            track = target_data.nla_tracks.new()
            track.name = clip_name
            strip = track.strips.new(clip_name, start, target_action)
            strip.blend_type = "REPLACE"
            strip.extrapolation = "NOTHING"
            target_data.action = None
            if root_motion and root_action:
                root_track = root_motion.animation_data.nla_tracks.new()
                root_track.name = clip_name
                root_strip = root_track.strips.new(clip_name, start, root_action)
                root_strip.blend_type = "REPLACE"
                root_strip.extrapolation = "NOTHING"
                root_motion.animation_data.action = None
            created.append(clip_name)
    finally:
        source_data.action = previous_source_action
        if previous_source_slot is not None and hasattr(source_data, "action_slot"):
            source_data.action_slot = previous_source_slot
        target_data.action = previous_target_action
        if previous_target_slot is not None and hasattr(target_data, "action_slot"):
            target_data.action_slot = previous_target_slot
        for track, was_muted in source_track_mutes:
            track.mute = was_muted
        for track, was_muted in target_track_mutes:
            track.mute = was_muted
        for track in target_data.nla_tracks:
            if any(strip.action is not None and strip.action.name.startswith("CRAI_Retarget_") for strip in track.strips):
                track.mute = False
        scene.frame_set(original_frame)
        bpy.context.view_layer.update()

    ik_controls = add_ik_authoring_controls(target, params)
    # IK constraints are authoring controls. Keep them muted during export so
    # the baked retargeted animation is deterministic and portable to glTF.
    constraints = [constraint for pose in target.pose.bones for constraint in pose.constraints
                   if constraint.name.startswith("CRAI_IK_")]
    for constraint in constraints:
        constraint.mute = True
    for item in foot_lock_controls:
        item["constraint"].mute = True

    from asset_qa import inspect_animation_playback, write_report
    report = write_report(manifest["output_qa"], require_rig=True, require_animation=False)
    report["required_animation_clips"] = created
    report["retargeting"] = {
        "source_armature": source.name,
        "target_armature": target.name,
        "mapped_bone_count": len(mapping),
        "bone_map": mapping,
        "clips": created,
        "root_motion_policy": root_motion_policy,
        "root_motion_object": root_motion.name if root_motion else None,
        "root_motion_samples": len(root_motion_records),
        "ik_controls": ik_controls,
        "ik_constraints_muted_for_glb_export": True,
        "foot_lock_enabled": foot_lock_enabled,
        "foot_lock_controls": [
            {
                "source_bone": item["source_bone"],
                "target_bone": item["target_bone"],
                "side": item["side"],
                "constraint": item["constraint"].name,
                "pole_target": item["pole"].name if item["pole"] else None,
                "baked": True,
            }
            for item in foot_lock_controls
        ],
        "source_blend": relative,
    }
    target_actions = [
        strip.action
        for track in target_data.nla_tracks
        for strip in track.strips
        if strip.action is not None and strip.action.name.startswith("CRAI_Retarget_")
    ]
    target_animation_channels = sum(1 for action in target_actions if action_has_animation(action))
    report["retargeting"]["target_animation_action_count"] = target_animation_channels
    animation_quality, animation_issues = inspect_animation_playback([target], target_actions)
    report["animation_quality"] = animation_quality
    report["issues"].extend(animation_issues)
    animation_quality_passed = not any(issue.get("severity") == "error" for issue in animation_issues)
    report["passed"] = report["passed"] and animation_quality_passed and len(mapping) >= 5 and bool(created) and target_animation_channels >= len(created)
    if not report["passed"]:
        raise RuntimeError("Retargeting QA did not pass")
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)

    # Restore the authoring controls as disabled constraints in the saved blend.
    render_preview(manifest["output_preview"], (0, 0, 0.9))
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    bpy.ops.object.select_all(action="DESELECT")
    export_objects = {target.name: target}
    for obj in bpy.context.scene.objects:
        current = obj
        is_child = False
        while current.parent is not None:
            if current.parent == target:
                is_child = True
                break
            current = current.parent
        if obj.type == "MESH" and (
            is_child or any(modifier.type == "ARMATURE" and modifier.object == target for modifier in obj.modifiers)
        ):
            export_objects[obj.name] = obj
    if root_motion is not None:
        export_objects[root_motion.name] = root_motion
        parent = root_motion.parent
        while parent is not None:
            export_objects[parent.name] = parent
            parent = parent.parent
    for obj in export_objects.values():
        obj.select_set(True)
    bpy.context.view_layer.objects.active = target
    bpy.ops.export_scene.gltf(
        filepath=os.path.abspath(manifest["output_glb"]),
        export_format="GLB",
        use_selection=True,
        export_skins=True,
        export_morph=True,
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
    print("CRAI_RIG_RETARGET_RESULT " + json.dumps(report["retargeting"]))


def action_has_animation(action):
    return any(curve.keyframe_points for curve in action_fcurves(action))


if __name__ == "__main__":
    main()
