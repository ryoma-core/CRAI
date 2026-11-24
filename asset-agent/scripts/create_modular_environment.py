import argparse
import json
import math
import os
import sys

import bpy
from mathutils import Vector


def arguments():
    argv = sys.argv
    argv = argv[argv.index("--") + 1:] if "--" in argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", required=True)
    return parser.parse_args(argv)


def pbr_material(name, color, metallic=0.0, roughness=0.7):
    material = bpy.data.materials.new(name)
    material.diffuse_color = (*color, 1.0)
    material.use_nodes = True
    shader = material.node_tree.nodes.get("Principled BSDF")
    if shader:
        shader.inputs["Base Color"].default_value = (*color, 1.0)
        shader.inputs["Metallic"].default_value = metallic
        shader.inputs["Roughness"].default_value = roughness
    return material


def box(name, location, dimensions, material, bevel=0.0):
    bpy.ops.mesh.primitive_cube_add(size=1.0, location=location)
    obj = bpy.context.object
    obj.name = name
    obj.dimensions = dimensions
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    obj.data.materials.append(material)
    if bevel > 0:
        modifier = obj.modifiers.new("Edge_Bevel", "BEVEL")
        modifier.width = bevel
        modifier.segments = 2
        obj.modifiers.new("Weighted_Normals", "WEIGHTED_NORMAL")
    return obj


def render_preview(output_path):
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_EEVEE_NEXT"
    scene.render.resolution_x = 768
    scene.render.resolution_y = 512
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.filepath = os.path.abspath(output_path)
    camera_data = bpy.data.cameras.new("CRAI_Environment_Preview_Camera")
    camera = bpy.data.objects.new("CRAI_Environment_Preview_Camera", camera_data)
    scene.collection.objects.link(camera)
    camera.location = (7.5, -9.0, 6.2)
    direction = Vector((0.0, 0.0, 1.5)) - Vector(camera.location)
    camera.rotation_euler = direction.to_track_quat("-Z", "Y").to_euler()
    camera.data.lens = 42
    scene.camera = camera
    light_data = bpy.data.lights.new("CRAI_Environment_Preview_Key", type="AREA")
    light = bpy.data.objects.new("CRAI_Environment_Preview_Key", light_data)
    scene.collection.objects.link(light)
    light.location = (2.0, -4.0, 7.0)
    light.data.energy = 1600
    light.data.shape = "DISK"
    light.data.size = 7
    bpy.context.view_layer.update()
    bpy.ops.render.render(write_still=True)
    scene.camera = None
    bpy.data.objects.remove(camera, do_unlink=True)
    bpy.data.objects.remove(light, do_unlink=True)


def main():
    args = arguments()
    with open(args.manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    preset = params.get("environment_preset", "laboratory")
    if preset not in ("laboratory", "corridor", "industrial_room"):
        raise ValueError("environment_preset must be laboratory, corridor, or industrial_room")
    width = float(params.get("width", 8.0))
    length = float(params.get("length", 10.0))
    height = float(params.get("height", 3.5))
    for value, label in ((width, "width"), (length, "length"), (height, "height")):
        if not math.isfinite(value) or value < 3.0 or value > 30.0:
            raise ValueError(label + " must be between 3 and 30 meters")

    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.object.delete(use_global=False)

    concrete = pbr_material("CRAI_Concrete", (0.22, 0.25, 0.27), roughness=0.88)
    floor_mat = pbr_material("CRAI_Floor", (0.12, 0.15, 0.17), roughness=0.58)
    metal = pbr_material("CRAI_Industrial_Metal", (0.18, 0.22, 0.25), metallic=0.78, roughness=0.32)
    accent = pbr_material("CRAI_Safety_Accent", (0.72, 0.24, 0.055), metallic=0.18, roughness=0.48)
    emissive = pbr_material("CRAI_Light_Diffuser", (0.72, 0.82, 0.92), roughness=0.28)
    shader = emissive.node_tree.nodes.get("Principled BSDF")
    if shader and "Emission Color" in shader.inputs:
        shader.inputs["Emission Color"].default_value = (0.55, 0.72, 1.0, 1.0)
        shader.inputs["Emission Strength"].default_value = 2.0

    objects = []
    objects.append(box("CRAI_Floor_Module", (0, 0, -0.12), (width, length, 0.24), floor_mat, 0.04))
    wall_thickness = 0.22
    objects.append(box("CRAI_Wall_Back", (0, length / 2, height / 2), (width, wall_thickness, height), concrete, 0.035))
    objects.append(box("CRAI_Wall_Left", (-width / 2, 0, height / 2), (wall_thickness, length, height), concrete, 0.035))
    objects.append(box("CRAI_Wall_Right", (width / 2, 0, height / 2), (wall_thickness, length, height), concrete, 0.035))
    if preset != "corridor":
        objects.append(box("CRAI_Wall_Front_Left", (-width * 0.32, -length / 2, height / 2), (width * 0.36, wall_thickness, height), concrete, 0.035))
        objects.append(box("CRAI_Wall_Front_Right", (width * 0.32, -length / 2, height / 2), (width * 0.36, wall_thickness, height), concrete, 0.035))
        objects.append(box("CRAI_Door_Lintel", (0, -length / 2, height - 0.18), (width * 0.28, wall_thickness, 0.36), accent, 0.025))

    # Reusable structural modules: corner columns, wall ribs, ceiling beams.
    for x in (-width / 2 + 0.18, width / 2 - 0.18):
        for y in (-length / 2 + 0.18, length / 2 - 0.18):
            objects.append(box("CRAI_Column_Module", (x, y, height / 2), (0.34, 0.34, height), metal, 0.035))
    rib_count = max(2, int(length // 2.5))
    for index in range(1, rib_count):
        y = -length / 2 + length * index / rib_count
        for x in (-width / 2 + 0.3, width / 2 - 0.3):
            objects.append(box("CRAI_Wall_Rib_Module", (x, y, height / 2), (0.12, 0.16, height * 0.86), metal, 0.018))
        objects.append(box("CRAI_Ceiling_Beam_Module", (0, y, height - 0.12), (width, 0.18, 0.24), metal, 0.025))

    # Repeated ceiling luminaires and service conduits provide readable scale.
    light_count = max(2, int(length // 3.0))
    for index in range(light_count):
        y = -length * 0.35 + (length * 0.7 * index / max(1, light_count - 1))
        objects.append(box("CRAI_Light_Fixture", (0, y, height - 0.28), (1.15, 0.34, 0.08), emissive, 0.025))
        objects.append(box("CRAI_Service_Pipe", (width * 0.32, y, height - 0.42), (0.10, length / light_count, 0.10), accent, 0.025))

    if preset == "laboratory":
        for x in (-width * 0.28, width * 0.28):
            objects.append(box("CRAI_Lab_Workbench", (x, 0.5, 0.9), (1.35, 2.2, 0.16), metal, 0.04))
            objects.append(box("CRAI_Lab_Cabinet", (x, 0.5, 0.42), (1.2, 1.9, 0.8), concrete, 0.04))
    elif preset == "industrial_room":
        for x in (-width * 0.28, width * 0.28):
            objects.append(box("CRAI_Machine_Base", (x, 0.5, 0.65), (1.5, 1.8, 1.3), metal, 0.08))
            objects.append(box("CRAI_Machine_Warning_Panel", (x, -0.43, 1.15), (0.9, 0.06, 0.32), accent, 0.025))

    bpy.context.view_layer.update()
    collision_manifest = []
    for obj in objects:
        obj["crai_module"] = obj.name
        obj["crai_collision"] = "box"
        bounds = [Vector(corner) for corner in obj.bound_box]
        local_min = Vector(tuple(min(point[axis] for point in bounds) for axis in range(3)))
        local_max = Vector(tuple(max(point[axis] for point in bounds) for axis in range(3)))
        local_center = (local_min + local_max) * 0.5
        local_half = (local_max - local_min) * 0.5
        world_scale = obj.matrix_world.to_scale()
        world_center = obj.matrix_world @ local_center
        world_half = Vector(tuple(local_half[axis] * abs(world_scale[axis]) for axis in range(3)))
        world_rotation = obj.matrix_world.to_quaternion()
        collision_manifest.append({
            "entity": obj.name,
            "shape": "box",
            "center": [round(float(v), 5) for v in world_center],
            "half_extents": [round(float(v), 5) for v in world_half],
            "rotation_quaternion": [round(float(v), 7) for v in world_rotation],
        })

    from asset_qa import write_report
    report = write_report(manifest["output_qa"], require_rig=False, require_animation=False)
    report["environment_preset"] = preset
    report["module_count"] = len(objects)
    report["collision_manifest"] = collision_manifest
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)

    render_preview(manifest["output_preview"])
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.export_scene.gltf(
        filepath=os.path.abspath(manifest["output_glb"]),
        export_format="GLB",
        export_apply=True,
        export_cameras=False,
        export_lights=False,
    )
    print("CRAI_ENVIRONMENT_RESULT " + json.dumps({
        "preset": preset,
        "module_count": len(objects),
        "collision_count": len(collision_manifest),
    }))


if __name__ == "__main__":
    main()
