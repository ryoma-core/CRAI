import argparse
import json
import os
import sys
import bpy

def arguments():
    argv = sys.argv
    argv = argv[argv.index("--") + 1:] if "--" in argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", required=True)
    return parser.parse_args(argv)

def material(name, color, metallic=0.0, roughness=0.65):
    mat = bpy.data.materials.new(name)
    mat.diffuse_color = (*color, 1.0)
    mat.use_nodes = True
    bsdf = mat.node_tree.nodes.get("Principled BSDF")
    if bsdf:
        bsdf.inputs["Base Color"].default_value = (*color, 1.0)
        bsdf.inputs["Metallic"].default_value = metallic
        bsdf.inputs["Roughness"].default_value = roughness
    return mat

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

def main():
    args = arguments()
    with open(args.manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    shape = params.get("shape", "crate")
    if shape not in ("crate", "pillar", "sphere"):
        raise ValueError("Unsupported static prop shape")
    scale = float(params.get("scale", 1.0))
    if not 0.1 <= scale <= 10.0:
        raise ValueError("Scale must be between 0.1 and 10")
    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.object.delete(use_global=False)
    wood = material("CRAI_Wood", (0.32, 0.16, 0.07), roughness=0.82)
    metal = material("CRAI_Metal", (0.12, 0.14, 0.17), metallic=0.72, roughness=0.32)
    if shape == "crate":
        bpy.ops.mesh.primitive_cube_add(size=2 * scale)
        body = bpy.context.object
        body.name = "CRAI_Crate_Body"
        body.data.materials.append(wood)
        bevel = body.modifiers.new("Edge_Bevel", "BEVEL")
        bevel.width = 0.08 * scale
        bevel.segments = 3
        body.modifiers.new("Weighted_Normals", "WEIGHTED_NORMAL")
        for z in (-0.55, 0.55):
            bpy.ops.mesh.primitive_cube_add(size=1, location=(0, 0, z * scale))
            rail = bpy.context.object
            rail.name = "CRAI_Crate_Rail"
            rail.dimensions = (2.0 * scale, 0.12 * scale, 0.12 * scale)
            bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
            rail.data.materials.append(metal)
    elif shape == "pillar":
        bpy.ops.mesh.primitive_cylinder_add(vertices=8, radius=0.65 * scale, depth=2.5 * scale)
        obj = bpy.context.object
        obj.name = "CRAI_Stone_Pillar"
        obj.data.materials.append(wood)
        bevel = obj.modifiers.new("Edge_Bevel", "BEVEL")
        bevel.width = 0.08 * scale
        bevel.segments = 2
        obj.modifiers.new("Weighted_Normals", "WEIGHTED_NORMAL")
    else:
        bpy.ops.mesh.primitive_uv_sphere_add(segments=32, ring_count=16, radius=scale)
        obj = bpy.context.object
        obj.name = "CRAI_Orb"
        obj.data.materials.append(metal)
        bpy.ops.object.shade_smooth()
    bpy.ops.object.select_all(action="SELECT")
    bpy.context.view_layer.objects.active = bpy.context.selected_objects[0]
    from asset_qa import write_report
    write_report(manifest["output_qa"], require_rig=False, require_animation=False)
    render_preview(manifest["output_preview"], (0, 0, 0))
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    bpy.ops.export_scene.gltf(filepath=os.path.abspath(manifest["output_glb"]), export_format="GLB", export_apply=True, export_cameras=False, export_lights=False)
    print("CRAI_ASSET_RESULT " + json.dumps({"blend": manifest["output_blend"], "glb": manifest["output_glb"], "shape": shape}))

if __name__ == "__main__":
    main()
