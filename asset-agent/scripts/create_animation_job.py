import argparse
import json
import os
import sys

import bpy
import create_humanoid_character as humanoid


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
        raise ValueError("source_blend must resolve inside the registered Asset Project directory")
    if not os.path.isfile(source) or not source.lower().endswith(".blend"):
        raise ValueError("source_blend must reference an existing .blend file inside the Asset Project")
    return source


def remove_previous_crai_animation(armature):
    data = armature.animation_data
    if data is not None:
        if data.action is not None and data.action.name.startswith("CRAI_"):
            data.action = None
        for track in list(data.nla_tracks):
            generated_track = any(
                strip.action is not None and strip.action.name.startswith("CRAI_")
                for strip in track.strips
            )
            if generated_track:
                data.nla_tracks.remove(track)
    for action in list(bpy.data.actions):
        if action.name.startswith("CRAI_") and action.users == 0:
            bpy.data.actions.remove(action)


def main():
    args = arguments()
    with open(args.manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    source_relative = params.get("source_blend", "")
    if not isinstance(source_relative, str) or not source_relative.strip():
        raise ValueError("animation_authoring requires source_blend")
    source = resolve_source(manifest["asset_project_root"], source_relative.strip())
    bpy.ops.wm.open_mainfile(filepath=source)

    requested_armature = params.get("armature_name")
    armatures = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    if requested_armature:
        armatures = [obj for obj in armatures if obj.name == requested_armature]
    if not armatures:
        raise RuntimeError("The source .blend does not contain the requested armature")
    armature = armatures[0]
    remove_previous_crai_animation(armature)

    animation_clips = humanoid.create_basic_animation_clips(armature, params)
    from asset_qa import write_report
    report = write_report(manifest["output_qa"], require_rig=True, require_animation=True)
    report["animation_clips"] = animation_clips
    report["animation_profile"] = params.get("animation_profile", "baseline")
    report["animation_fps"] = bpy.context.scene.render.fps
    report["animation_source_blend"] = source_relative
    report["animation_controller"] = {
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
        "runtime_implementation": "metadata_only"
    }
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)

    output_blend = os.path.abspath(manifest["output_blend"])
    output_glb = os.path.abspath(manifest["output_glb"])
    humanoid.render_preview(manifest["output_preview"], (0, 0, 0.85))
    bpy.ops.wm.save_as_mainfile(filepath=output_blend)
    bpy.ops.object.select_all(action="DESELECT")
    export_objects = {armature.name: armature}
    for obj in bpy.context.scene.objects:
        current = obj
        is_child = False
        while current.parent is not None:
            if current.parent == armature:
                is_child = True
                break
            current = current.parent
        if obj.type == "MESH" and (
            is_child or any(modifier.type == "ARMATURE" and modifier.object == armature for modifier in obj.modifiers)
        ):
            export_objects[obj.name] = obj
    for obj in export_objects.values():
        obj.select_set(True)
    bpy.context.view_layer.objects.active = armature
    if not hasattr(bpy.ops.export_scene, "gltf"):
        raise RuntimeError("Blender glTF exporter is unavailable")
    bpy.ops.export_scene.gltf(
        filepath=output_glb,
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
    print("CRAI_ANIMATION_JOB_RESULT " + json.dumps({
        "source_blend": source_relative,
        "armature": armature.name,
        "animation_clips": animation_clips,
        "blend": output_blend,
        "glb": output_glb,
    }))


if __name__ == "__main__":
    main()
