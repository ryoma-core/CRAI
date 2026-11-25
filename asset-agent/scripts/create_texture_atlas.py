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


def resolve_source(root, relative):
    root = os.path.realpath(root)
    source = os.path.realpath(os.path.join(root, relative))
    if os.path.commonpath([root, source]) != root:
        raise ValueError("source_blend must stay inside the registered Asset Project")
    if not os.path.isfile(source) or not source.lower().endswith(".blend"):
        raise ValueError("source_blend must be an existing project-relative .blend file")
    return source


def render_preview(output_path, target):
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_EEVEE_NEXT"
    scene.render.resolution_x = 768
    scene.render.resolution_y = 512
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.filepath = os.path.abspath(output_path)
    camera_data = bpy.data.cameras.new("CRAI_Atlas_Preview_Camera")
    camera = bpy.data.objects.new("CRAI_Atlas_Preview_Camera", camera_data)
    scene.collection.objects.link(camera)
    camera.location = target + Vector((5.0, -7.0, 5.0))
    camera.rotation_euler = (target - camera.location).to_track_quat("-Z", "Y").to_euler()
    camera.data.lens = 48
    scene.camera = camera
    light_data = bpy.data.lights.new("CRAI_Atlas_Preview_Key", type="AREA")
    light = bpy.data.objects.new("CRAI_Atlas_Preview_Key", light_data)
    scene.collection.objects.link(light)
    light.location = target + Vector((2.0, -4.0, 6.0))
    light.data.energy = 1300
    light.data.shape = "DISK"
    light.data.size = 5
    bpy.context.view_layer.update()
    bpy.ops.render.render(write_still=True)
    scene.camera = None
    bpy.data.objects.remove(camera, do_unlink=True)
    bpy.data.objects.remove(light, do_unlink=True)


def set_active_image(material, image):
    if not material.use_nodes:
        material.use_nodes = True
    nodes = material.node_tree.nodes
    for node in nodes:
        node.select = False
    node = nodes.new("ShaderNodeTexImage")
    node.name = "CRAI_Bake_Target"
    node.image = image
    node.select = True
    nodes.active = node
    return node


def bake_image(scene, target, materials, image, bake_type):
    for material in materials:
        set_active_image(material, image)
    scene.render.bake.use_selected_to_active = False
    scene.render.bake.margin = 12
    scene.render.bake.use_clear = True
    if bake_type == "DIFFUSE":
        scene.render.bake.use_pass_color = True
        scene.render.bake.use_pass_direct = False
        scene.render.bake.use_pass_indirect = False
    bpy.context.view_layer.objects.active = target
    bpy.ops.object.select_all(action="DESELECT")
    target.select_set(True)
    bpy.ops.object.bake(type=bake_type)
    for material in materials:
        nodes = material.node_tree.nodes
        target_node = nodes.get("CRAI_Bake_Target")
        if target_node:
            nodes.remove(target_node)


def bake_scalar_channel(scene, target, materials, image, channel):
    backups = []
    for material in materials:
        if not material.use_nodes:
            material.use_nodes = True
        tree = material.node_tree
        nodes = tree.nodes
        links = tree.links
        output = next((node for node in nodes if node.type == "OUTPUT_MATERIAL"), None)
        principled = next((node for node in nodes if node.type == "BSDF_PRINCIPLED"), None)
        if output is None:
            output = nodes.new("ShaderNodeOutputMaterial")
        emission = nodes.new("ShaderNodeEmission")
        emission.name = "CRAI_Temporary_Bake_Emission"
        source_socket = principled.inputs[channel] if principled and channel in principled.inputs else None
        old_surface_links = list(output.inputs["Surface"].links)
        old_color_links = list(emission.inputs["Color"].links)
        old_default = emission.inputs["Color"].default_value[:]
        for link in old_surface_links:
            links.remove(link)
        if source_socket and source_socket.is_linked:
            source = source_socket.links[0].from_socket
            links.new(source, emission.inputs["Color"])
        elif source_socket:
            value = source_socket.default_value
            scalar = float(value) if isinstance(value, (int, float)) else float(value[0])
            emission.inputs["Color"].default_value = (scalar, scalar, scalar, 1.0)
        else:
            scalar = 0.5 if channel == "Roughness" else 0.0
            emission.inputs["Color"].default_value = (scalar, scalar, scalar, 1.0)
        links.new(emission.outputs["Emission"], output.inputs["Surface"])
        backups.append((material, output, emission, old_surface_links, old_default))
    try:
        bake_image(scene, target, materials, image, "EMIT")
    finally:
        for material, output, emission, old_surface_links, old_default in backups:
            tree = material.node_tree
            links = tree.links
            for link in list(output.inputs["Surface"].links):
                links.remove(link)
            for link in old_surface_links:
                links.new(link.from_socket, link.to_socket)
            tree.nodes.remove(emission)


def make_atlas_material(name, images):
    material = bpy.data.materials.new(name)
    material.use_nodes = True
    nodes = material.node_tree.nodes
    links = material.node_tree.links
    principled = nodes.get("Principled BSDF")
    output = nodes.get("Material Output")
    if principled is None or output is None:
        raise RuntimeError("Blender Principled BSDF material nodes are unavailable")
    for image_name, socket_name, color_space in (
        ("base_color", "Base Color", "sRGB"),
        ("roughness", "Roughness", "Non-Color"),
        ("metallic", "Metallic", "Non-Color"),
    ):
        image = images[image_name]
        image.colorspace_settings.name = color_space
        texture = nodes.new("ShaderNodeTexImage")
        texture.image = image
        texture.label = "CRAI Atlas " + image_name
        links.new(texture.outputs["Color"], principled.inputs[socket_name])
    normal_image = images["normal"]
    normal_image.colorspace_settings.name = "Non-Color"
    normal_texture = nodes.new("ShaderNodeTexImage")
    normal_texture.image = normal_image
    normal_texture.label = "CRAI Atlas normal"
    normal_map = nodes.new("ShaderNodeNormalMap")
    links.new(normal_texture.outputs["Color"], normal_map.inputs["Color"])
    links.new(normal_map.outputs["Normal"], principled.inputs["Normal"])
    return material


def main():
    with open(arguments().manifest, "r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    params = manifest.get("parameters") or {}
    relative = params.get("source_blend", "")
    if not isinstance(relative, str) or not relative.strip():
        raise ValueError("texture_atlas requires source_blend")
    source = resolve_source(manifest["asset_project_root"], relative.strip())
    bpy.ops.wm.open_mainfile(filepath=source)
    if bpy.context.object is not None and bpy.context.object.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")

    requested = params.get("mesh_names") or []
    if not isinstance(requested, list) or len(requested) > 128 or any(not isinstance(name, str) for name in requested):
        raise ValueError("mesh_names must be an array of at most 128 mesh object names")
    meshes = [obj for obj in bpy.context.scene.objects if obj.type == "MESH" and (not requested or obj.name in requested)]
    if requested and len(meshes) != len(requested):
        raise ValueError("One or more mesh_names do not exist in the source .blend")
    if not meshes:
        raise RuntimeError("Texture atlas requires at least one mesh object")
    armature_targets = {
        modifier.object.name
        for obj in meshes for modifier in obj.modifiers
        if modifier.type == "ARMATURE" and modifier.object is not None
    }
    rigged_mesh_count = sum(
        1 for obj in meshes
        if any(modifier.type == "ARMATURE" and modifier.object is not None for modifier in obj.modifiers)
    )
    if rigged_mesh_count not in (0, len(meshes)):
        raise RuntimeError("Texture atlas cannot join a mixture of rigged and unrigged mesh objects")
    if len(armature_targets) > 1:
        raise RuntimeError("Texture atlas cannot join meshes driven by different armatures; split the request by rig")
    if len(meshes) > 1 and any(obj.data.shape_keys for obj in meshes):
        raise RuntimeError("Multi-mesh texture atlas does not merge independent shape-key datablocks yet; bake a single facial/character mesh per job")
    resolution = int(params.get("resolution", 2048))
    if resolution not in (512, 1024, 2048, 4096):
        raise ValueError("resolution must be 512, 1024, 2048, or 4096")

    bpy.ops.object.select_all(action="DESELECT")
    for obj in meshes:
        obj.select_set(True)
    target = meshes[0]
    bpy.context.view_layer.objects.active = target
    if len(meshes) > 1:
        bpy.ops.object.join()
        target = bpy.context.view_layer.objects.active
    target.name = "CRAI_TextureAtlas_Mesh"

    if target.data.uv_layers.get("CRAI_AtlasUV") is None:
        uv_layer = target.data.uv_layers.new(name="CRAI_AtlasUV")
    else:
        uv_layer = target.data.uv_layers["CRAI_AtlasUV"]
    target.data.uv_layers.active = uv_layer
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.uv.smart_project(island_margin=0.02, area_weight=0.0, correct_aspect=True, scale_to_bounds=False)
    bpy.ops.object.mode_set(mode="OBJECT")

    if not target.data.materials:
        default_material = bpy.data.materials.new("CRAI_Atlas_Source_Default")
        default_material.diffuse_color = (0.65, 0.65, 0.65, 1.0)
        target.data.materials.append(default_material)
    materials = list(dict.fromkeys(material for material in target.data.materials if material is not None))
    for material in materials:
        if not material.use_nodes:
            material.use_nodes = True

    output_dir = os.path.dirname(os.path.abspath(manifest["output_qa"]))
    image_specs = {
        "base_color": ("CRAI_Atlas_BaseColor", "basecolor.png"),
        "roughness": ("CRAI_Atlas_Roughness", "roughness.png"),
        "metallic": ("CRAI_Atlas_Metallic", "metallic.png"),
        "normal": ("CRAI_Atlas_Normal", "normal.png"),
    }
    images = {}
    for key, (name, filename) in image_specs.items():
        image = bpy.data.images.new(name, width=resolution, height=resolution, alpha=False, float_buffer=False)
        image.filepath_raw = os.path.join(output_dir, filename)
        image.file_format = "PNG"
        images[key] = image

    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    scene.cycles.samples = int(params.get("bake_samples", 16))
    scene.cycles.samples = max(1, min(scene.cycles.samples, 128))
    scene.render.bake.margin = 12
    bake_image(scene, target, materials, images["base_color"], "DIFFUSE")
    bake_scalar_channel(scene, target, materials, images["roughness"], "Roughness")
    bake_scalar_channel(scene, target, materials, images["metallic"], "Metallic")
    bake_image(scene, target, materials, images["normal"], "NORMAL")

    atlas_material = make_atlas_material("CRAI_PBR_Texture_Atlas", images)
    target.data.materials.clear()
    target.data.materials.append(atlas_material)
    for polygon in target.data.polygons:
        polygon.material_index = 0
    target["crai_texture_atlas"] = True
    target["crai_atlas_resolution"] = resolution
    target["crai_atlas_uv"] = "CRAI_AtlasUV"
    for image in images.values():
        image.pack()
        image.save()

    from asset_qa import write_report
    report = write_report(manifest["output_qa"], require_rig=False, require_animation=False)
    triangle_count = sum(len(poly.vertices) - 2 for poly in target.data.polygons)
    report["texture_atlas"] = {
        "mesh": target.name,
        "source_mesh_count": len(meshes),
        "resolution": resolution,
        "uv_layer": "CRAI_AtlasUV",
        "material_count_after_atlas": len(target.data.materials),
        "triangle_count": triangle_count,
        "maps": {key: os.path.basename(image.filepath_raw) for key, image in images.items()},
        "bake_engine": "CYCLES",
        "bake_samples": scene.cycles.samples,
    }
    report["passed"] = report["passed"] and target.data.uv_layers.get("CRAI_AtlasUV") is not None and len(target.data.materials) == 1 and triangle_count > 0
    atlas_uv_overlap = next((item for item in report.get("uv_overlap", []) if item.get("mesh") == target.name), None)
    report["texture_atlas"]["uv_overlap"] = atlas_uv_overlap
    report["texture_atlas"]["minimum_texture_resolution"] = min(
        min(int(image.size[0]), int(image.size[1])) for image in images.values()
    )
    report["passed"] = report["passed"] and atlas_uv_overlap is not None and atlas_uv_overlap["overlap_area_ratio"] <= 0.01
    report["passed"] = report["passed"] and all(
        int(image.size[0]) >= resolution and int(image.size[1]) >= resolution
        for image in images.values()
    )
    if not report["passed"]:
        raise RuntimeError("Texture atlas QA failed")
    with open(manifest["output_qa"], "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)

    bounds = [target.matrix_world @ Vector(corner) for corner in target.bound_box]
    center = sum(bounds, Vector()) / len(bounds)
    render_preview(manifest["output_preview"], center)
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    bpy.ops.object.select_all(action="DESELECT")
    export_objects = {target.name: target}
    for modifier in target.modifiers:
        if modifier.type == "ARMATURE" and modifier.object is not None:
            export_objects[modifier.object.name] = modifier.object
    if target.parent is not None and target.parent.type == "ARMATURE":
        export_objects[target.parent.name] = target.parent
    for obj in export_objects.values():
        obj.select_set(True)
    bpy.context.view_layer.objects.active = target
    bpy.ops.export_scene.gltf(
        filepath=os.path.abspath(manifest["output_glb"]),
        export_format="GLB",
        use_selection=True,
        export_apply=False,
        export_skins=True,
        export_morph=True,
        export_animations=True,
        export_animation_mode="NLA_TRACKS",
        export_yup=True,
        export_cameras=False,
        export_lights=False,
    )
    print("CRAI_TEXTURE_ATLAS_RESULT " + json.dumps(report["texture_atlas"]))


if __name__ == "__main__":
    main()
