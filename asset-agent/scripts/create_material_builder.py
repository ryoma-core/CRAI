import argparse
import json
import os
import sys
import bpy
from mathutils import Vector

def arguments():
    argv=sys.argv
    argv=argv[argv.index("--")+1:] if "--" in argv else []
    parser=argparse.ArgumentParser()
    parser.add_argument("--manifest",required=True)
    return parser.parse_args(argv)

def resolve_file(root,relative,required=True):
    if not isinstance(relative,str) or not relative.strip():
        if required: raise ValueError("Required project-relative path is missing")
        return None
    root=os.path.realpath(root); path=os.path.realpath(os.path.join(root,relative))
    if os.path.commonpath([root,path])!=root: raise ValueError("Texture path escapes Asset Project")
    if not os.path.isfile(path):
        if required: raise ValueError("Texture file does not exist: "+relative)
        return None
    if os.path.getsize(path)<=0 or os.path.getsize(path)>64*1024*1024: raise ValueError("Texture must be 1 byte to 64 MiB")
    if os.path.splitext(path)[1].lower() not in (".png",".jpg",".jpeg",".webp",".tif",".tiff"): raise ValueError("Unsupported texture extension")
    return path

def selected_meshes(names):
    if not isinstance(names,list) or len(names)>128 or any(not isinstance(n,str) for n in names): raise ValueError("mesh_names must be an array of at most 128 strings")
    meshes=[o for o in bpy.context.scene.objects if o.type=="MESH" and (not names or o.name in names)]
    if names and len(meshes)!=len(names): raise ValueError("One or more mesh_names do not exist")
    if not meshes: raise RuntimeError("Material Builder requires at least one mesh")
    return meshes

def ensure_uv(meshes,mode):
    if mode not in ("preserve","smart_project"): raise ValueError("uv_mode must be preserve or smart_project")
    for obj in meshes:
        if mode=="smart_project":
            layer=obj.data.uv_layers.get("CRAI_MaterialUV") or obj.data.uv_layers.new(name="CRAI_MaterialUV")
            obj.data.uv_layers.active=layer
            bpy.ops.object.select_all(action="DESELECT"); obj.select_set(True); bpy.context.view_layer.objects.active=obj
            bpy.ops.object.mode_set(mode="EDIT"); bpy.ops.mesh.select_all(action="SELECT")
            bpy.ops.uv.smart_project(island_margin=0.02,area_weight=0.0,correct_aspect=True,scale_to_bounds=False)
            bpy.ops.object.mode_set(mode="OBJECT")
        elif len(obj.data.uv_layers)==0: raise RuntimeError("preserve mode requires an existing UV layer on "+obj.name)
        if obj.data.uv_layers.active is None: obj.data.uv_layers.active=obj.data.uv_layers[0]

def load_texture(root,relative,required,color_space,loaded):
    path=resolve_file(root,relative,required)
    if path is None: return None
    image=bpy.data.images.load(path,check_existing=False)
    width,height=int(image.size[0]),int(image.size[1])
    if width<4 or height<4 or width>8192 or height>8192: raise ValueError("Texture dimensions outside 4..8192: "+relative)
    image.colorspace_settings.name=color_space; image.pack()
    loaded[relative]={"width":width,"height":height,"color_space":color_space,"packed":image.packed_file is not None}
    return image

def build_material(params,root,report):
    loaded={}
    maps={
        "base_color":load_texture(root,params.get("base_color_texture",""),True,"sRGB",loaded),
        "normal":load_texture(root,params.get("normal_texture",""),False,"Non-Color",loaded),
        "roughness":load_texture(root,params.get("roughness_texture",""),False,"Non-Color",loaded),
        "metallic":load_texture(root,params.get("metallic_texture",""),False,"Non-Color",loaded),
        "ao":load_texture(root,params.get("ao_texture",""),False,"Non-Color",loaded),
    }
    if len({(v["width"],v["height"]) for v in loaded.values()})>1: raise RuntimeError("All supplied material maps must have identical dimensions")
    material=bpy.data.materials.new("CRAI_Generated_PBR_Material"); material.use_nodes=True
    nodes,links=material.node_tree.nodes,material.node_tree.links; nodes.clear()
    output=nodes.new("ShaderNodeOutputMaterial"); output.location=(700,80)
    shader=nodes.new("ShaderNodeBsdfPrincipled"); shader.location=(420,80)
    links.new(shader.outputs["BSDF"],output.inputs["Surface"])
    created={}
    for key,image in maps.items():
        if image is None: continue
        texture=nodes.new("ShaderNodeTexImage"); texture.image=image; texture.label=key.replace("_"," ").title()
        texture.location=(-650,400-len(created)*180); created[key]=texture
    links.new(created["base_color"].outputs["Color"],shader.inputs["Base Color"])
    if "roughness" in created: links.new(created["roughness"].outputs["Color"],shader.inputs["Roughness"])
    if "metallic" in created: links.new(created["metallic"].outputs["Color"],shader.inputs["Metallic"])
    if "normal" in created:
        normal=nodes.new("ShaderNodeNormalMap"); normal.location=(-100,-200)
        links.new(created["normal"].outputs["Color"],normal.inputs["Color"]); links.new(normal.outputs["Normal"],shader.inputs["Normal"])
    if "ao" in created:
        multiply=nodes.new("ShaderNodeMixRGB"); multiply.blend_type="MULTIPLY"; multiply.inputs["Fac"].default_value=1.0; multiply.location=(-100,350)
        links.new(created["base_color"].outputs["Color"],multiply.inputs["Color1"]); links.new(created["ao"].outputs["Color"],multiply.inputs["Color2"])
        links.new(multiply.outputs["Color"],shader.inputs["Base Color"])
    report["maps"]=loaded; report["material"]=material.name; report["node_count"]=len(nodes)
    report["connections"]={"base_color":True,"roughness":"roughness" in created,"metallic":"metallic" in created,"normal":"normal" in created,"ambient_occlusion":"ao" in created}
    return material

def render_preview(path,target):
    scene=bpy.context.scene; scene.render.engine="BLENDER_EEVEE_NEXT"
    scene.render.resolution_x=768; scene.render.resolution_y=512; scene.render.resolution_percentage=100
    scene.render.image_settings.file_format="PNG"; scene.render.filepath=os.path.abspath(path)
    camera_data=bpy.data.cameras.new("CRAI_Material_Preview_Camera"); camera=bpy.data.objects.new("CRAI_Material_Preview_Camera",camera_data); scene.collection.objects.link(camera)
    camera.location=target+Vector((5.0,-7.0,5.0)); camera.rotation_euler=(target-camera.location).to_track_quat("-Z","Y").to_euler(); scene.camera=camera
    light_data=bpy.data.lights.new("CRAI_Material_Preview_Key",type="AREA"); light=bpy.data.objects.new("CRAI_Material_Preview_Key",light_data); scene.collection.objects.link(light)
    light.location=target+Vector((2.0,-4.0,6.0)); light.data.energy=1300; light.data.shape="DISK"; light.data.size=5
    bpy.context.view_layer.update(); bpy.ops.render.render(write_still=True)
    scene.camera=None; bpy.data.objects.remove(camera,do_unlink=True); bpy.data.objects.remove(light,do_unlink=True)

def main():
    with open(arguments().manifest,"r",encoding="utf-8") as handle: manifest=json.load(handle)
    params=manifest.get("parameters") or {}; root=manifest["asset_project_root"]
    source=resolve_file(root,params.get("source_blend",""),True)
    if not source.lower().endswith(".blend"): raise ValueError("source_blend must reference a .blend file")
    bpy.ops.wm.open_mainfile(filepath=source)
    meshes=selected_meshes(params.get("mesh_names") or [])
    uv_mode=params.get("uv_mode","smart_project"); ensure_uv(meshes,uv_mode)
    report={"uv_mode":uv_mode,"mesh_names":[o.name for o in meshes]}
    material=build_material(params,root,report)
    for obj in meshes:
        obj.data.materials.clear(); obj.data.materials.append(material)
        for polygon in obj.data.polygons: polygon.material_index=0
    from asset_qa import write_report
    qa=write_report(manifest["output_qa"],require_rig=False,require_animation=False); qa["material_builder"]=report
    uv_ok=all(len(o.data.uv_layers)>0 for o in meshes)
    base_ok=bool(report.get("maps",{}).get(params.get("base_color_texture","")))
    qa["material_builder"]["uv_valid"]=uv_ok; qa["material_builder"]["base_color_present"]=base_ok
    qa["material_builder"]["material_qa_passed"]=uv_ok and base_ok and report["connections"]["base_color"]
    qa["passed"]=bool(qa.get("passed")) and qa["material_builder"]["material_qa_passed"]
    with open(manifest["output_qa"],"w",encoding="utf-8") as handle: json.dump(qa,handle,ensure_ascii=False,indent=2)
    if not qa["passed"]: raise RuntimeError("Material Builder QA failed")
    bounds=[o.matrix_world@Vector(corner) for o in meshes for corner in o.bound_box]
    center=sum(bounds,Vector())/len(bounds); render_preview(manifest["output_preview"],center)
    bpy.ops.wm.save_as_mainfile(filepath=os.path.abspath(manifest["output_blend"]))
    bpy.ops.object.select_all(action="DESELECT")
    for obj in meshes:
        obj.select_set(True)
        for modifier in obj.modifiers:
            if modifier.type=="ARMATURE" and modifier.object is not None: modifier.object.select_set(True)
    bpy.context.view_layer.objects.active=meshes[0]
    bpy.ops.export_scene.gltf(filepath=os.path.abspath(manifest["output_glb"]),export_format="GLB",use_selection=True,
        export_apply=False,export_skins=True,export_morph=True,export_animations=True,export_animation_mode="NLA_TRACKS",
        export_yup=True,export_cameras=False,export_lights=False)
    print("CRAI_MATERIAL_BUILDER_RESULT "+json.dumps(qa["material_builder"]))

if __name__=="__main__": main()
