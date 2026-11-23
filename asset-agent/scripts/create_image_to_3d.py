import argparse
import json
import os
import bpy
from mathutils import Vector

def arguments():
    parser = argparse.ArgumentParser()
    parser.add_argument("--", dest="manifest", nargs="?")
    import sys
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    parser = argparse.ArgumentParser()
    parser.add_argument("manifest")
    return parser.parse_args(argv)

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
    source_glb = os.path.abspath(manifest["output_glb"])
    if not os.path.isfile(source_glb):
        raise RuntimeError("Image-to-3D provider output GLB is missing")
    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.object.delete(use_global=False)
    result = bpy.ops.import_scene.gltf(filepath=source_glb)
    if "FINISHED" not in result:
        raise RuntimeError("Blender glTF importer did not finish")
    meshes = [obj for obj in bpy.context.scene.objects if obj.type == "MESH"]
    if not meshes:
        raise RuntimeError("Imported GLB contains no mesh objects")
    corners = [obj.matrix_world @ Vector(corner) for obj in meshes for corner in obj.bound_box]
    minimum = Vector((min(point.x for point in corners), min(point.y for point in corners), min(point.z for point in corners)))
    maximum = Vector((max(point.x for point in corners), max(point.y for point in corners), max(point.z for point in corners)))
    center = (minimum + maximum) * 0.5
    from asset_qa import write_report
    report = write_report(manifest["output_qa"], require_rig=False, require_animation=False)
    report["generation_provider"] = "TRELLIS.2-4B"
    report["source_glb_imported_by_blender"] = True
    report["bounds_min"] = list(minimum)
    report["bounds_max"] = list(maximum)
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)
    render_preview(manifest["output_preview"], center)
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    print("CRAI_IMAGE_TO_3D_IMPORT_OK " + json.dumps({"mesh_count": len(meshes), "bounds_min": list(minimum), "bounds_max": list(maximum)}))

if __name__ == "__main__":
    main()
