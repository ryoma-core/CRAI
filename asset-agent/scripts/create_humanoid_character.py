import argparse
import json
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

def create_basic_animation_clips(armature):
    import math
    scene = bpy.context.scene
    pose_bones = list(armature.pose.bones)
    if not pose_bones:
        raise RuntimeError("Generated armature has no pose bones")
    frames = (1, 13, 25, 37, 49)
    clips = {
        "Idle": (0.035, 0.035, 0.0),
        "Walk": (0.42, 0.55, 0.035),
        "Run": (0.78, 0.85, 0.07),
    }
    animation_data = armature.animation_data_create()
    for clip_name, (leg_amplitude, arm_amplitude, root_bob) in clips.items():
        action = bpy.data.actions.new("CRAI_" + clip_name)
        # Keyframe insertion targets the active Action. Creating the NLA strip
        # before assigning it leaves the named strip Action potentially empty.
        animation_data.action = action
        for frame_index, frame in enumerate(frames):
            phase = (frame_index / 4.0) * math.tau
            scene.frame_set(frame)
            for bone in pose_bones:
                name = bone.name.lower()
                base_rotation = bone.rotation_euler.copy()
                base_location = bone.location.copy()
                if any(token in name for token in ("thigh", "upleg", "upper_leg", "calf", "shin", "foot", "leg")):
                    side = -1.0 if any(token in name for token in ("left", ".l", "_l")) else 1.0
                    bone.rotation_euler.x = base_rotation.x + math.sin(phase) * leg_amplitude * side
                elif any(token in name for token in ("upperarm", "forearm", "hand", "arm")):
                    side = 1.0 if any(token in name for token in ("left", ".l", "_l")) else -1.0
                    bone.rotation_euler.x = base_rotation.x + math.sin(phase) * arm_amplitude * side
                elif any(token in name for token in ("pelvis", "hips", "root")):
                    bone.location.z = base_location.z + abs(math.sin(phase)) * root_bob
                bone.keyframe_insert(data_path="rotation_euler", frame=frame, group=bone.name)
                bone.keyframe_insert(data_path="location", frame=frame, group=bone.name)
        track = animation_data.nla_tracks.new()
        track.name = clip_name
        strip = track.strips.new(clip_name, 1, action)
        strip.name = clip_name
        strip.frame_end = frames[-1]
        animation_data.action = None
    scene.frame_set(1)
    return list(clips.keys())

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
    mat = bpy.data.materials.new("CRAI_Character_Base")
    mat.diffuse_color = (0.72, 0.48, 0.36, 1.0)
    mat.use_nodes = True
    shader = mat.node_tree.nodes.get("Principled BSDF")
    if shader:
        shader.inputs["Base Color"].default_value = (0.72, 0.48, 0.36, 1.0)
        shader.inputs["Roughness"].default_value = 0.78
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
    animation_clips = create_basic_animation_clips(armatures[0])

    from asset_qa import write_report
    qa_report = write_report(manifest["output_qa"], require_rig=True, require_animation=True)
    qa_report["attached_assets"] = attached_assets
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
        export_nla_strips=True,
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
