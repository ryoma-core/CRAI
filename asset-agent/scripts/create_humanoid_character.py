import argparse
import json
import math
import os
import sys
import bpy
from mathutils import Vector

ALLOWED = {
    "gender": {"neutral", "male", "female"},
    "age": {"baby", "child", "young", "old"},
    "muscle": {"minmuscle", "averagemuscle", "maxmuscle"},
    "weight": {"minweight", "averageweight", "maxweight"},
    "height": {"minheight", "average", "maxheight"},
    "proportions": {"min", "average", "max"},
    "race": {"universal", "african", "asian", "caucasian"},
}

def arguments():
    argv = sys.argv
    argv = argv[argv.index("--") + 1:] if "--" in argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", required=True)
    return parser.parse_args(argv)

from mathutils import Vector

def render_preview(output_path, target):
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_EEVEE_NEXT"
    scene.render.resolution_x = 512
    scene.render.resolution_y = 512
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.filepath = os.path.abspath(output_path)
    camera_data = bpy.data.cameras.new("CRAI_Preview_Camera")
    camera = bpy.data.objects.new("CRAI_Preview_Camera", camera_data)
    scene.collection.objects.link(camera)
    camera.location = (4.2, -6.0, target[2] + 2.2)
    direction = Vector(target) - Vector(camera.location)
    camera.rotation_euler = direction.to_track_quat("-Z", "Y").to_euler()
    camera.data.lens = 52
    scene.camera = camera
    light_data = bpy.data.lights.new("CRAI_Preview_Key", type="AREA")
    light = bpy.data.objects.new("CRAI_Preview_Key", light_data)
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

def attach_mpfb_asset(asset_fragment, asset_subdir, asset_type, basemesh):
    if not asset_fragment:
        return None
    from mpfb.services.assetservice import AssetService
    from mpfb.services.humanservice import HumanService
    absolute_path = AssetService.find_asset_absolute_path(asset_fragment, asset_subdir=asset_subdir)
    if not absolute_path:
        raise RuntimeError("MPFB asset was not found in the installed asset library: " + asset_subdir + "/" + asset_fragment)
    return HumanService.add_mhclo_asset(
        absolute_path,
        basemesh,
        asset_type=asset_type,
        material_type="GAMEENGINE",
        set_up_rigging=True,
        interpolate_weights=True,
        import_subrig=True,
        import_weights=True,
    )

def create_basic_animation_clips(armature, params):
    """Create separate, game-oriented baseline clips on the MPFB deform rig.

    These are procedural blocking animations, not a substitute for hand-authored
    polish or motion capture. Every clip is exported as its own NLA strip.
    """
    import math

    scene = bpy.context.scene
    pose_bones = list(armature.pose.bones)
    if not pose_bones:
        raise RuntimeError("Generated armature has no pose bones")

    clip_profiles = {
        "Idle":   {"frames": 49, "kind": "idle",   "leg": 0.025, "arm": 0.035, "bob": 0.012},
        "Walk":   {"frames": 49, "kind": "cycle",  "leg": 0.42,  "arm": 0.34,  "bob": 0.025},
        "Run":    {"frames": 49, "kind": "cycle",  "leg": 0.78,  "arm": 0.62,  "bob": 0.055},
        "Jump":   {"frames": 37, "kind": "jump",   "leg": 0.32,  "arm": 0.72,  "bob": 0.16},
        "Attack": {"frames": 31, "kind": "attack", "leg": 0.12,  "arm": 0.25,  "bob": 0.0},
        "Hit":    {"frames": 25, "kind": "hit",    "leg": 0.10,  "arm": 0.52,  "bob": 0.0},
        "Death":  {"frames": 49, "kind": "death",  "leg": 0.24,  "arm": 0.58,  "bob": 0.0},
    }

    clip_profiles.update({
        "Attack_1": {"frames": 31, "kind": "attack", "leg": 0.12, "arm": 0.30, "bob": 0.0, "variant": 1},
        "Attack_2": {"frames": 37, "kind": "attack", "leg": 0.18, "arm": 0.42, "bob": 0.0, "variant": 2},
        "Attack_3": {"frames": 43, "kind": "attack", "leg": 0.24, "arm": 0.54, "bob": 0.0, "variant": 3},
        "Hit_Front": {"frames": 25, "kind": "hit", "leg": 0.10, "arm": 0.52, "bob": 0.0, "direction": "front"},
        "Hit_Back": {"frames": 25, "kind": "hit", "leg": 0.10, "arm": 0.52, "bob": 0.0, "direction": "back"},
        "Hit_Left": {"frames": 25, "kind": "hit", "leg": 0.10, "arm": 0.52, "bob": 0.0, "direction": "left"},
        "Hit_Right": {"frames": 25, "kind": "hit", "leg": 0.10, "arm": 0.52, "bob": 0.0, "direction": "right"},
    })
    animation_profile = params.get("animation_profile", "baseline")
    if animation_profile not in ("baseline", "combat"):
        raise ValueError("animation_profile must be baseline or combat")
    requested_clips = params.get("animation_clips", [])
    if not isinstance(requested_clips, list):
        raise ValueError("animation_clips must be an array")
    if any(not isinstance(name, str) for name in requested_clips):
        raise ValueError("animation_clips entries must be strings")
    if len(requested_clips) != len(set(requested_clips)):
        raise ValueError("animation_clips cannot contain duplicates")
    unsupported = [name for name in requested_clips if name not in clip_profiles]
    if unsupported:
        raise ValueError("Unsupported animation clip names: " + ", ".join(unsupported))
    # Preserve the controller contract; user clips extend the baseline.
    required_clips = ["Idle", "Walk", "Run", "Jump", "Attack", "Hit", "Death"]
    if animation_profile == "combat":
        required_clips += ["Attack_1", "Attack_2", "Attack_3", "Hit_Front", "Hit_Back", "Hit_Left", "Hit_Right"]
    requested_clips = list(dict.fromkeys(required_clips + requested_clips))
    clip_profiles = {name: clip_profiles[name] for name in requested_clips}
    fps = int(params.get("animation_fps", 24))
    if fps < 12 or fps > 60:
        raise ValueError("animation_fps must be between 12 and 60")
    scene.render.fps = fps

    def bone_role(name):
        value = name.lower().replace(" ", "_")
        if any(token in value for token in ("pelvis", "hips", "root")):
            return "root"
        if any(token in value for token in ("thigh", "upleg", "upper_leg", "calf", "shin", "foot", "ankle", "toe", "leg")):
            return "leg"
        if any(token in value for token in ("upperarm", "upper_arm", "forearm", "hand", "wrist", "clavicle", "shoulder", "arm")):
            return "arm"
        if any(token in value for token in ("spine", "chest", "torso", "neck")):
            return "spine"
        if "head" in value:
            return "head"
        return "other"

    def bone_side(name):
        value = name.lower()
        if any(token in value for token in ("left", ".l", "_l", "-l")):
            return -1.0
        if any(token in value for token in ("right", ".r", "_r", "-r")):
            return 1.0
        return 1.0

    rest_pose = {
        bone.name: (bone.rotation_euler.copy(), bone.location.copy())
        for bone in pose_bones
    }
    # Euler channels must be active while rotation_euler is keyed. Otherwise a
    # quaternion-mode bone can retain inert Euler curves in the exported GLB.
    for bone in pose_bones:
        bone.rotation_mode = "XYZ"

    animation_data = armature.animation_data_create()
    previous_action = animation_data.action
    previous_slot = getattr(animation_data, "action_slot", None)
    created = []
    for clip_name, profile in clip_profiles.items():
        frame_count = profile["frames"]
        kind = profile["kind"]
        if kind in ("cycle", "idle", "death"):
            frame_samples = [1, 9, 17, 25, 33, 41, 49]
        elif kind == "attack":
            frame_samples = [1, int(frame_count * 0.25), int(frame_count * 0.50), int(frame_count * 0.75), frame_count]
        elif kind == "hit":
            frame_samples = [1, 7, 13, 19, 25]
        else:
            frame_samples = [1, 10, 19, 28, 37]
        frame_samples = [frame for frame in frame_samples if frame <= frame_count]
        action = bpy.data.actions.new("CRAI_" + clip_name)
        action["crai_clip_name"] = clip_name
        action["crai_category"] = kind
        action["crai_loop"] = kind in ("idle", "cycle")
        action["crai_fps"] = fps
        animation_data.action = action

        for index, frame in enumerate(frame_samples):
            progress = index / max(1, len(frame_samples) - 1)
            phase = progress * math.tau
            gait = math.sin(phase)
            bounce = abs(math.sin(phase * 2.0))
            if kind == "attack":
                impact = (0.0, 0.35, 1.0, 0.18, 0.0)[min(index, 4)]
            elif kind == "hit":
                impact = (0.0, 1.0, 0.28, 0.0, 0.0)[min(index, 4)]
            elif kind == "death":
                impact = (0.0, 0.18, 0.52, 0.86, 1.0)[min(index, 4)]
            elif kind == "jump":
                impact = math.sin(math.pi * progress)
            else:
                impact = 0.0

            scene.frame_set(frame)
            for bone in pose_bones:
                role = bone_role(bone.name)
                side = bone_side(bone.name)
                rest_rotation, rest_location = rest_pose[bone.name]
                bone.rotation_euler = rest_rotation.copy()
                bone.location = rest_location.copy()

                if kind in ("cycle", "idle"):
                    if role == "leg":
                        bone.rotation_euler.x += gait * profile["leg"] * side
                    elif role == "arm":
                        bone.rotation_euler.x -= gait * profile["arm"] * side
                    elif role == "root":
                        bone.location.z += bounce * profile["bob"]
                    elif role == "spine":
                        bone.rotation_euler.x += bounce * profile["bob"] * 0.35
                elif kind == "jump":
                    if role == "root":
                        bone.location.z += impact * profile["bob"]
                    elif role == "leg":
                        bone.rotation_euler.x += impact * profile["leg"] * side
                    elif role == "arm":
                        bone.rotation_euler.x -= impact * profile["arm"] * side
                    elif role == "spine":
                        bone.rotation_euler.x -= impact * 0.16
                elif kind == "attack":
                    variant = int(profile.get("variant", 1))
                    if role == "arm":
                        dominant = 1.0 if side > 0 else 0.28
                        if variant == 1:
                            bone.rotation_euler.y -= impact * profile["arm"] * 2.8 * dominant
                        elif variant == 2:
                            bone.rotation_euler.z += impact * profile["arm"] * 2.4 * side
                            bone.rotation_euler.y -= impact * 0.35 * dominant
                        else:
                            bone.rotation_euler.z += impact * profile["arm"] * 2.8 * side
                        bone.rotation_euler.x -= impact * 0.18 * side
                    elif role == "spine":
                        bone.rotation_euler.z += impact * (0.22 if variant != 3 else 0.38)
                    elif role == "leg":
                        bone.rotation_euler.x -= impact * profile["leg"] * side
                elif kind == "hit":
                    direction = profile.get("direction", "front")
                    if role == "spine":
                        if direction == "front":
                            bone.rotation_euler.x -= impact * 0.42
                        elif direction == "back":
                            bone.rotation_euler.x += impact * 0.42
                        elif direction == "left":
                            bone.rotation_euler.y -= impact * 0.38
                        else:
                            bone.rotation_euler.y += impact * 0.38
                    elif role == "head":
                        bone.rotation_euler.x += impact * (0.22 if direction == "front" else -0.18)
                    elif role == "arm":
                        bone.rotation_euler.z += impact * 0.42 * side
                    elif role == "leg":
                        bone.rotation_euler.x += impact * profile["leg"] * side
                elif kind == "death":
                    if role == "root":
                        bone.location.z -= impact * 0.42
                    elif role == "spine":
                        bone.rotation_euler.x += impact * 0.62
                    elif role == "head":
                        bone.rotation_euler.x += impact * 0.30
                    elif role == "arm":
                        bone.rotation_euler.z += impact * profile["arm"] * side
                    elif role == "leg":
                        bone.rotation_euler.x += impact * profile["leg"] * side

                bone.keyframe_insert(data_path="rotation_euler", frame=frame, group=bone.name)
                bone.keyframe_insert(data_path="location", frame=frame, group=bone.name)

        track = animation_data.nla_tracks.new()
        track.name = clip_name
        track["crai_generated"] = True
        strip = track.strips.new(clip_name, 1, action)
        strip.name = clip_name
        strip.frame_end = frame_samples[-1]
        strip.blend_type = "REPLACE"
        strip.extrapolation = "NOTHING"
        animation_data.action = None
        created.append(clip_name)

    if previous_action is not None:
        animation_data.action = previous_action
        if previous_slot is not None and hasattr(animation_data, "action_slot"):
            animation_data.action_slot = previous_slot
    # Keep XYZ as the rig rotation mode: the generated Actions contain Euler
    # curves, and switching back to quaternion mode would make those curves inert.
    scene.frame_set(1)
    bpy.context.view_layer.update()
    return created

def main():
    if bpy.app.version < (4, 2, 0):
        raise RuntimeError("MPFB2 requires Blender 4.2 or newer")
    if not hasattr(bpy.ops, "mpfb") or not hasattr(bpy.ops.mpfb, "create_human"):
        raise RuntimeError("MPFB Extension is not installed/enabled. Install it in Blender Preferences > Get Extensions.")
    if not hasattr(bpy.ops.mpfb, "add_standard_rig"):
        raise RuntimeError("MPFB rigging operators are unavailable. Check the MPFB installation.")

    with open(arguments().manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    for key, allowed in ALLOWED.items():
        value = params.get(key, {
            "gender":"neutral","age":"young","muscle":"averagemuscle",
            "weight":"averageweight","height":"average","proportions":"average","race":"universal"
        }[key])
        if value not in allowed:
            raise ValueError("Unsupported MPFB phenotype value for " + key + ": " + str(value))

    scene = bpy.context.scene
    settings = {
        "MPFB_NH_add_phenotype": True,
        "MPFB_NH_phenotype_gender": params.get("gender", "neutral"),
        "MPFB_NH_phenotype_age": params.get("age", "young"),
        "MPFB_NH_phenotype_muscle": params.get("muscle", "averagemuscle"),
        "MPFB_NH_phenotype_weight": params.get("weight", "averageweight"),
        "MPFB_NH_phenotype_height": params.get("height", "average"),
        "MPFB_NH_phenotype_proportions": params.get("proportions", "average"),
        "MPFB_NH_phenotype_race": params.get("race", "universal"),
        "MPFB_NH_phenotype_influence": 1.0,
        "MPFB_NH_add_breast": False,
        "MPFB_NH_scale_factor": "METER",
        "MPFB_NH_detailed_helpers": True,
        "MPFB_NH_extra_vertex_groups": True,
        "MPFB_NH_mask_helpers": True,
        "MPFB_NH_preselect_group": "body",
        "MPFB_ADR_standard_rig": "game_engine",
        "MPFB_ADR_import_weights": True,
    }
    missing = [name for name in settings if not hasattr(scene, name)]
    if missing:
        raise RuntimeError("MPFB property schema mismatch; missing: " + ", ".join(missing))
    for name, value in settings.items():
        setattr(scene, name, value)

    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.object.delete(use_global=False)
    result = bpy.ops.mpfb.create_human()
    if "FINISHED" not in result:
        raise RuntimeError("MPFB create_human operator did not finish")
    basemesh = bpy.context.view_layer.objects.active
    if basemesh is None or basemesh.type != "MESH":
        raise RuntimeError("MPFB did not return an active base mesh")

    # Apply a single game-friendly Principled material to the generated base mesh.
    skin_color = params.get("skin_base_color", [0.72, 0.48, 0.36])
    if not isinstance(skin_color, list) or len(skin_color) != 3:
        raise ValueError("skin_base_color must contain three linear RGB values")
    skin_color = [float(value) for value in skin_color]
    if any(not math.isfinite(value) or value < 0.0 or value > 1.0 for value in skin_color):
        raise ValueError("skin_base_color values must be finite and between 0 and 1")
    skin_roughness = float(params.get("skin_roughness", 0.78))
    skin_metallic = float(params.get("skin_metallic", 0.0))
    if not 0.0 <= skin_roughness <= 1.0 or not 0.0 <= skin_metallic <= 1.0:
        raise ValueError("skin_roughness and skin_metallic must be between 0 and 1")
    mat = bpy.data.materials.new("CRAI_Character_Base")
    mat.diffuse_color = (*skin_color, 1.0)
    mat.use_nodes = True
    shader = mat.node_tree.nodes.get("Principled BSDF")
    if shader:
        shader.inputs["Base Color"].default_value = (*skin_color, 1.0)
        shader.inputs["Roughness"].default_value = skin_roughness
        shader.inputs["Metallic"].default_value = skin_metallic
    for obj in bpy.context.scene.objects:
        if obj.type == "MESH":
            obj.data.materials.clear()
            obj.data.materials.append(mat)

    scene.MPFB_ADR_standard_rig = "game_engine"
    result = bpy.ops.mpfb.add_standard_rig()
    if "FINISHED" not in result:
        raise RuntimeError("MPFB add_standard_rig operator did not finish")
    armatures = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    if not armatures:
        raise RuntimeError("MPFB did not create a usable armature")
    attached_assets = []
    clothing_asset = str(params.get("clothing_asset", "")).strip()
    hair_asset = str(params.get("hair_asset", "")).strip()
    if clothing_asset:
        attach_mpfb_asset(clothing_asset, "clothes", "clothes", basemesh)
        attached_assets.append({"type": "clothes", "asset": clothing_asset})
    if hair_asset:
        attach_mpfb_asset(hair_asset, "hair", "hair", basemesh)
        attached_assets.append({"type": "hair", "asset": hair_asset})
    accessory_assets = params.get("accessory_assets", [])
    if not isinstance(accessory_assets, list) or len(accessory_assets) > 8:
        raise ValueError("accessory_assets must be an array with at most eight MPFB asset fragments")
    for accessory in accessory_assets:
        if not isinstance(accessory, str) or not accessory.strip() or not accessory.lower().endswith(".mhclo"):
            raise ValueError("Every accessory_assets entry must be a non-empty MPFB .mhclo fragment")
        attach_mpfb_asset(accessory.strip(), "clothes", "clothes", basemesh)
        attached_assets.append({"type": "accessory", "asset": accessory.strip()})
    animation_clips = create_basic_animation_clips(armatures[0], params)

    from asset_qa import write_report
    qa_report = write_report(manifest["output_qa"], require_rig=True, require_animation=True)
    qa_report["attached_assets"] = attached_assets
    qa_report["animation_clips"] = animation_clips
    qa_report["animation_profile"] = params.get("animation_profile", "baseline")
    qa_report["animation_fps"] = scene.render.fps
    qa_report["animation_controller"] = {
        "states": ["Idle", "Walk", "Run", "Jump", "Attack", "Hit", "Death"],
        "blend_seconds": {"locomotion": 0.18, "jump": 0.10, "combat": 0.08, "terminal": 0.12},
        "transitions": [
            {"from": "Idle", "to": "Walk", "when": "move_speed > 0.1"},
            {"from": "Walk", "to": "Run", "when": "move_speed >= run_threshold"},
            {"from": "Run", "to": "Walk", "when": "move_speed < run_threshold"},
            {"from": "*", "to": "Jump", "when": "grounded == false"},
            {"from": "Jump", "to": "Idle|Walk|Run", "when": "grounded == true"},
            {"from": "*", "to": "Attack", "when": "attack_event"},
            {"from": "*", "to": "Hit", "when": "hit_event"},
            {"from": "*", "to": "Death", "when": "health <= 0"}
        ],
        "root_motion": {"enabled": False, "policy": "in_place"},
        "runtime_implementation": "metadata_only",
    }
    qa_report["pbr_material"] = {
        "base_color_linear": skin_color,
        "roughness": skin_roughness,
        "metallic": skin_metallic,
    }
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(qa_report, handle, ensure_ascii=False, indent=2)

    output_blend = os.path.abspath(manifest["output_blend"])
    output_glb = os.path.abspath(manifest["output_glb"])
    render_preview(manifest["output_preview"], (0, 0, 0.85))
    bpy.ops.wm.save_as_mainfile(filepath=output_blend)
    if not hasattr(bpy.ops.export_scene, "gltf"):
        raise RuntimeError("Blender glTF exporter is unavailable")
    bpy.ops.export_scene.gltf(
        filepath=output_glb,
        export_format="GLB",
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
    print("CRAI_CHARACTER_RESULT " + json.dumps({
        "blend": output_blend,
        "glb": output_glb,
        "generator": "MPFB2",
        "rig": "game_engine",
        "animation_clips": animation_clips,
        "phenotype": {key: params.get(key) for key in ALLOWED},
    }))

if __name__ == "__main__":
    main()
