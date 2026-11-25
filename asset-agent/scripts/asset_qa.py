import json
import math
import os
import bpy
from asset_quality_metrics import uv_overlap_metrics, skin_weight_metrics, foot_sliding_metrics
from asset_geometry_budget import estimate_geometry_payload, evaluate_geometry_budget

def action_fcurves(action, slot=None):
    # Blender 5.0 removed Action.fcurves. Blender 4.4/4.5 already has
    # slotted Actions, so prefer the matching ActionSlot channelbag whenever possible.
    if hasattr(action, "layers") and hasattr(action, "slots"):
        slots = [slot] if slot is not None else list(action.slots)
        curves = []
        for layer in action.layers:
            for strip in layer.strips:
                if not hasattr(strip, "channelbag"):
                    continue
                for action_slot in slots:
                    channelbag = strip.channelbag(action_slot)
                    if channelbag is not None:
                        curves.extend(list(channelbag.fcurves))
        return curves
    legacy_curves = getattr(action, "fcurves", None)
    return list(legacy_curves) if legacy_curves is not None else []

def action_has_keyframes(action):
    return any(len(curve.keyframe_points) > 0 for curve in action_fcurves(action))

def inspect_animation_playback(armatures, actions):
    scene = bpy.context.scene
    original_frame = scene.frame_current
    original_subframe = scene.frame_subframe
    playback = []
    issues = []
    for action in actions:
        clip_name = action.name.removeprefix("CRAI_")
        if clip_name.startswith("Retarget_"):
            clip_name = clip_name.removeprefix("Retarget_")
        if clip_name not in ("Idle", "Walk", "Run", "Jump", "Attack", "Hit", "Death", "Attack_1", "Attack_2", "Attack_3", "Hit_Front", "Hit_Back", "Hit_Left", "Hit_Right"):
            continue
        start, end = action.frame_range
        # Sample quarter points too: cyclic motion may return to rest at midpoint.
        sample_frames = sorted({
            int(round(start)),
            int(round(start + (end - start) * 0.25)),
            int(round(start + (end - start) * 0.50)),
            int(round(start + (end - start) * 0.75)),
            int(round(end))
        })
        matched_armatures = 0
        for armature in armatures:
            had_animation_data = armature.animation_data is not None
            animation_data = armature.animation_data_create()
            previous_action = animation_data.action
            previous_slot = getattr(animation_data, "action_slot", None)
            # Isolate the Action under inspection. Otherwise the generated NLA
            # strips can evaluate simultaneously and contaminate QA samples.
            track_mutes = [(track, track.mute) for track in animation_data.nla_tracks]
            for track, _ in track_mutes:
                track.mute = True
            pose_samples = []
            mesh_samples = []
            foot_samples = {}
            non_finite_pose = False
            non_finite_mesh = False
            sampled_vertex_count = 0
            try:
                animation_data.action = action
                matching_slot = None
                bone_names = []
                candidate_slots = list(action.slots) if hasattr(action, "slots") else [None]
                for candidate_slot in candidate_slots:
                    curves = action_fcurves(action, candidate_slot)
                    candidate_bones = [
                        bone.name for bone in armature.pose.bones
                        if any(curve.data_path.startswith('pose.bones["' + bone.name + '"].')
                               and len(curve.keyframe_points) > 0 for curve in curves)
                    ]
                    if candidate_bones:
                        matching_slot = candidate_slot
                        bone_names = candidate_bones
                        break
                if not bone_names:
                    continue
                if matching_slot is not None and hasattr(animation_data, "action_slot"):
                    animation_data.action_slot = matching_slot
                matched_armatures += 1
                skinned_meshes = [
                    obj for obj in scene.objects if obj.type == "MESH"
                    and any(modifier.type == "ARMATURE" and modifier.object == armature
                            for modifier in obj.modifiers)
                ]
                for frame in sample_frames:
                    scene.frame_set(frame)
                    bpy.context.view_layer.update()
                    depsgraph = bpy.context.evaluated_depsgraph_get()
                    evaluated_armature = armature.evaluated_get(depsgraph)
                    pose_snapshot = {}
                    for name in bone_names:
                        matrix = evaluated_armature.pose.bones[name].matrix
                        values = tuple(float(component) for row in matrix for component in row)
                        if not all(math.isfinite(value) for value in values):
                            non_finite_pose = True
                        pose_snapshot[name] = values
                    pose_samples.append(pose_snapshot)
                    mesh_snapshot = {}
                    frame_sampled_vertex_count = 0
                    for mesh_obj in skinned_meshes:
                        evaluated_mesh_obj = mesh_obj.evaluated_get(depsgraph)
                        evaluated_mesh = evaluated_mesh_obj.to_mesh()
                        try:
                            vertices = evaluated_mesh.vertices
                            stride = max(1, math.ceil(len(vertices) / 2048))
                            coordinates = []
                            for vertex in vertices[::stride]:
                                # Compare evaluated mesh-local coordinates so root/object motion
                                # cannot masquerade as skin deformation.
                                values = (float(vertex.co.x), float(vertex.co.y), float(vertex.co.z))
                                if not all(math.isfinite(value) for value in values):
                                    non_finite_mesh = True
                                coordinates.extend(values)
                            frame_sampled_vertex_count += len(coordinates) // 3
                            mesh_snapshot[mesh_obj.name] = tuple(coordinates)
                        finally:
                            evaluated_mesh_obj.to_mesh_clear()
                    sampled_vertex_count = max(sampled_vertex_count, frame_sampled_vertex_count)
                    mesh_samples.append(mesh_snapshot)

                if clip_name in ("Walk", "Run") and end - start <= 6000:
                    foot_bones = [
                        bone for bone in armature.pose.bones
                        if any(token in bone.name.lower() for token in ("foot", "ankle"))
                    ]
                    for frame in range(int(math.floor(start)), int(math.ceil(end)) + 1):
                        scene.frame_set(frame)
                        bpy.context.view_layer.update()
                        depsgraph = bpy.context.evaluated_depsgraph_get()
                        evaluated_armature = armature.evaluated_get(depsgraph)
                        for foot_bone in foot_bones:
                            world_position = armature.matrix_world @ evaluated_armature.pose.bones[foot_bone.name].matrix.translation
                            foot_samples.setdefault(foot_bone.name, []).append(
                                (float(world_position.x), float(world_position.y), float(world_position.z))
                            )
            finally:
                animation_data.action = previous_action
                if hasattr(animation_data, "action_slot"):
                    animation_data.action_slot = previous_slot
                for track, was_muted in track_mutes:
                    track.mute = was_muted
                if not had_animation_data:
                    armature.animation_data_clear()
                scene.frame_set(original_frame, subframe=original_subframe)
                bpy.context.view_layer.update()

            pose_changed = False
            if len(pose_samples) > 1:
                first = pose_samples[0]
                pose_changed = any(
                    abs(first[name][index] - sample[name][index]) > 1e-5
                    for sample in pose_samples[1:]
                    for name in first
                    for index in range(len(first[name]))
                )
            mesh_deformed = False
            max_mesh_displacement = 0.0
            if len(mesh_samples) > 1 and mesh_samples[0]:
                first_mesh = mesh_samples[0]
                for sample in mesh_samples[1:]:
                    for name in first_mesh:
                        if name not in sample or len(first_mesh[name]) != len(sample[name]):
                            continue
                        for index in range(0, len(first_mesh[name]), 3):
                            dx = first_mesh[name][index] - sample[name][index]
                            dy = first_mesh[name][index + 1] - sample[name][index + 1]
                            dz = first_mesh[name][index + 2] - sample[name][index + 2]
                            displacement = math.sqrt(dx * dx + dy * dy + dz * dz)
                            max_mesh_displacement = max(max_mesh_displacement, displacement)
                            mesh_deformed = mesh_deformed or displacement > 1e-5
            foot_sliding = {
                name: foot_sliding_metrics(samples, scene.render.fps / max(scene.render.fps_base, 1e-6))
                for name, samples in foot_samples.items()
            }
            playback.append({
                "action": action.name,
                "armature": armature.name,
                "sample_frames": sample_frames,
                "animated_bone_count": len(bone_names),
                "action_slot": getattr(matching_slot, "identifier", None),
                "pose_changed": pose_changed,
                "skinned_mesh_count": len(skinned_meshes),
                "sampled_vertex_count": sampled_vertex_count,
                "mesh_deformed": mesh_deformed,
                "max_mesh_displacement": round(max_mesh_displacement, 6),
                "foot_sliding": foot_sliding,
                "deformation_coordinate_space": "evaluated_mesh_local",
                "non_finite_transform": non_finite_pose,
                "non_finite_mesh_vertex": non_finite_mesh
            })
            if clip_name in ("Walk", "Run") and not foot_sliding:
                issues.append({
                    "severity": "warning",
                    "code": "missing_foot_bone_for_sliding_qa",
                    "message": f"Action {action.name} has no keyed or discoverable foot/ankle bones for foot-sliding evaluation."
                })
            if clip_name in ("Walk", "Run"):
                for foot_name, metrics in foot_sliding.items():
                    if metrics["contact_sample_count"] >= 3 and metrics["sliding_ratio"] > 0.35:
                        issues.append({
                            "severity": "warning",
                            "code": "foot_sliding_detected",
                            "message": "{} foot {} slides in {:.1%} of estimated contact samples.".format(
                                action.name, foot_name, metrics["sliding_ratio"]
                            )
                        })
            if non_finite_pose or non_finite_mesh:
                issues.append({
                    "severity": "error",
                    "code": "animation_non_finite_pose",
                    "message": f"Action {action.name} produced a non-finite evaluated pose or skinned mesh vertex."
                })
            if clip_name in ("Walk", "Run", "Jump", "Attack", "Hit", "Death", "Attack_1", "Attack_2", "Attack_3", "Hit_Front", "Hit_Back", "Hit_Left", "Hit_Right") and not pose_changed:
                issues.append({
                    "severity": "error",
                    "code": "animation_no_pose_motion",
                    "message": f"Action {action.name} has keyed deform-bone channels but no evaluated pose change across sampled frames."
                })
            if clip_name in ("Walk", "Run", "Jump", "Attack", "Hit", "Death") and (not skinned_meshes or not mesh_deformed):
                issues.append({
                    "severity": "error",
                    "code": "animation_mesh_not_deforming",
                    "message": f"Action {action.name} changed the armature pose without producing sampled deformation on an Armature-modified mesh."
                })
        if matched_armatures == 0:
            issues.append({
                "severity": "error",
                "code": "animation_not_bound_to_armature",
                "message": f"Action {action.name} has no keyed pose-bone channels matching a scene armature."
            })
    scene.frame_set(original_frame, subframe=original_subframe)
    bpy.context.view_layer.update()
    return playback, issues

def inspect_scene(require_rig=False, require_animation=False):
    meshes = [obj for obj in bpy.context.scene.objects if obj.type == "MESH"]
    armatures = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    triangle_count = 0
    source_triangle_count = 0
    evaluated_vertex_count_total = 0
    evaluated_edge_count_total = 0
    evaluated_polygon_count_total = 0
    evaluated_instance_count_total = 0
    evaluated_geometry_payload_unique_total = 0
    evaluated_geometry_payload_total = 0
    uv_meshes = 0
    material_slots = 0
    weighted_meshes = 0
    weighted_vertex_count = 0
    rigged_vertex_count = 0
    deform_group_count = 0
    issues = []
    non_finite_vertex_count = 0
    non_finite_object_transform_count = 0
    degenerate_polygon_count = 0
    texture_images = {}
    texture_resolutions = []
    uv_overlap_reports = []
    topology_reports = []
    mesh_geometry_reports = []
    evaluated_mesh_reports_by_pointer = {}
    unique_mesh_payloads = {}
    skin_weight_reports = []
    missing_texture_files = []
    texture_source_warnings = []
    used_materials = {}
    depsgraph = bpy.context.evaluated_depsgraph_get()
    for obj in meshes:
        if not all(math.isfinite(float(value)) for row in obj.matrix_world for value in row):
            non_finite_object_transform_count += 1
            issues.append({"severity": "error", "code": "non_finite_object_transform",
                           "message": f"Mesh object {obj.name} has a non-finite world transform."})
        for vertex in obj.data.vertices:
            if not all(math.isfinite(float(value)) for value in vertex.co):
                non_finite_vertex_count += 1
        for polygon in obj.data.polygons:
            if not math.isfinite(float(polygon.area)) or polygon.area <= 1e-12:
                degenerate_polygon_count += 1
        obj.data.calc_loop_triangles()
        source_triangle_count_for_mesh = len(obj.data.loop_triangles)
        source_triangle_count += source_triangle_count_for_mesh
        source_geometry_payload = estimate_geometry_payload(
            vertex_count=len(obj.data.vertices),
            loop_count=len(obj.data.loops),
            triangle_count=source_triangle_count_for_mesh,
            has_uv0=len(obj.data.uv_layers) > 0,
        )
        mesh_geometry_reports.append({
            "mesh": obj.name,
            "mesh_data": obj.data.name,
            "source_vertex_count": len(obj.data.vertices),
            "source_edge_count": len(obj.data.edges),
            "source_polygon_count": len(obj.data.polygons),
            "source_loop_triangle_count": source_triangle_count_for_mesh,
            "source_geometry_payload": source_geometry_payload,
        })
        unique_mesh_payloads[obj.data.as_pointer()] = source_geometry_payload
        if len(obj.data.uv_layers) > 0:
            uv_meshes += 1
            uv_layer = obj.data.uv_layers.active or obj.data.uv_layers[0]
            uv_triangles = [
                (
                    tuple((float(uv_layer.data[loop_index].uv.x), float(uv_layer.data[loop_index].uv.y))
                          for loop_index in triangle.loops),
                    tuple(int(vertex_index) for vertex_index in triangle.vertices),
                )
                for triangle in obj.data.loop_triangles
            ]
            uv_metrics = uv_overlap_metrics(uv_triangles)
            uv_metrics["mesh"] = obj.name
            uv_overlap_reports.append(uv_metrics)
        edge_uses = {}
        for polygon in obj.data.polygons:
            for edge in polygon.edge_keys:
                key = tuple(sorted(int(index) for index in edge))
                edge_uses[key] = edge_uses.get(key, 0) + 1
        topology_reports.append({
            "mesh": obj.name,
            "vertex_count": len(obj.data.vertices),
            "edge_count": len(obj.data.edges),
            "polygon_count": len(obj.data.polygons),
            "source_triangle_count": source_triangle_count_for_mesh,
            "boundary_edge_count": sum(1 for count in edge_uses.values() if count == 1),
            "non_manifold_edge_count": sum(1 for count in edge_uses.values() if count > 2),
            "loose_edge_count": sum(1 for edge in obj.data.edges if tuple(sorted(edge.vertices)) not in edge_uses),
        })

        # A vertex group existing is not proof of skinning: Blender exports can
        # contain empty groups, groups unrelated to the armature, or zero weights.
        bound_armature_modifiers = [
            modifier for modifier in obj.modifiers
            if modifier.type == "ARMATURE"
            and modifier.object is not None
            and modifier.object in armatures
        ]
        if bound_armature_modifiers:
            rigged_vertex_count += len(obj.data.vertices)
            deform_bone_names = set()
            for modifier in bound_armature_modifiers:
                armature_data = getattr(modifier.object, "data", None)
                if armature_data is not None:
                    deform_bone_names.update(
                        bone.name for bone in armature_data.bones if bone.use_deform
                    )
            deform_group_indices = {
                group.index for group in obj.vertex_groups
                if group.name in deform_bone_names
            }
            deform_group_count += len(deform_group_indices)
            vertex_weights = [
                [
                    float(assignment.weight)
                    for assignment in vertex.groups
                    if assignment.group in deform_group_indices
                ]
                for vertex in obj.data.vertices
            ]
            weight_metrics = skin_weight_metrics(vertex_weights)
            weight_metrics["mesh"] = obj.name
            skin_weight_reports.append(weight_metrics)
            mesh_weighted_vertices = weight_metrics["weighted_vertex_count"]
            weighted_vertex_count += mesh_weighted_vertices
            if mesh_weighted_vertices > 0:
                weighted_meshes += 1
    # Walk the dependency-graph instance iterator once. Evaluate each unique
    # evaluated Object once, then multiply its cost by its instance count.
    # This avoids materializing the same mesh repeatedly for linked instances.
    for object_instance in depsgraph.object_instances:
        evaluated_obj = object_instance.object
        if evaluated_obj is None or evaluated_obj.type != "MESH":
            continue
        pointer = evaluated_obj.as_pointer()
        existing = evaluated_mesh_reports_by_pointer.get(pointer)
        if existing is not None:
            existing["instance_count"] += 1
            continue

        material_slot_count_per_instance = sum(
            1 for slot in evaluated_obj.material_slots if slot.material is not None
        )
        for slot in evaluated_obj.material_slots:
            if slot.material is not None:
                used_materials[slot.material.as_pointer()] = slot.material

        evaluated_mesh = evaluated_obj.to_mesh(
            preserve_all_data_layers=True,
            depsgraph=depsgraph,
        )
        if evaluated_mesh is None:
            evaluated_mesh_reports_by_pointer[pointer] = {
                "mesh": evaluated_obj.name,
                "mesh_data": evaluated_obj.data.name if evaluated_obj.data else None,
                "instance_count": 1,
                "material_slot_count_per_instance": material_slot_count_per_instance,
                "evaluation_error": "to_mesh returned None",
            }
            issues.append({
                "severity": "warning",
                "code": "evaluated_mesh_unavailable",
                "message": f"Dependency graph did not provide evaluated mesh geometry for {evaluated_obj.name}.",
            })
            continue

        try:
            evaluated_vertex_count = len(evaluated_mesh.vertices)
            evaluated_edge_count = len(evaluated_mesh.edges)
            evaluated_polygon_count = len(evaluated_mesh.polygons)
            evaluated_mesh.calc_loop_triangles()
            evaluated_triangle_count = len(evaluated_mesh.loop_triangles)
            evaluated_geometry_payload = estimate_geometry_payload(
                vertex_count=evaluated_vertex_count,
                loop_count=len(evaluated_mesh.loops),
                triangle_count=evaluated_triangle_count,
                has_uv0=len(evaluated_mesh.uv_layers) > 0,
            )
            evaluated_mesh_reports_by_pointer[pointer] = {
                "mesh": evaluated_obj.name,
                "mesh_data": evaluated_obj.data.name if evaluated_obj.data else None,
                "instance_count": 1,
                "material_slot_count_per_instance": material_slot_count_per_instance,
                "evaluated_vertex_count_per_instance": evaluated_vertex_count,
                "evaluated_edge_count_per_instance": evaluated_edge_count,
                "evaluated_polygon_count_per_instance": evaluated_polygon_count,
                "evaluated_triangle_count_per_instance": evaluated_triangle_count,
                "evaluated_geometry_payload": evaluated_geometry_payload,
            }
        finally:
            evaluated_obj.to_mesh_clear()

    evaluated_mesh_reports = list(evaluated_mesh_reports_by_pointer.values())
    for evaluated_report in evaluated_mesh_reports:
        instance_count = evaluated_report["instance_count"]
        evaluated_instance_count_total += instance_count
        material_slots += evaluated_report["material_slot_count_per_instance"] * instance_count
        if "evaluation_error" in evaluated_report:
            continue

        vertices_per_instance = evaluated_report["evaluated_vertex_count_per_instance"]
        edges_per_instance = evaluated_report["evaluated_edge_count_per_instance"]
        polygons_per_instance = evaluated_report["evaluated_polygon_count_per_instance"]
        triangles_per_instance = evaluated_report["evaluated_triangle_count_per_instance"]
        payload_per_instance = evaluated_report["evaluated_geometry_payload"]["estimated_geometry_payload_bytes"]

        evaluated_vertex_count_total += vertices_per_instance * instance_count
        evaluated_edge_count_total += edges_per_instance * instance_count
        evaluated_polygon_count_total += polygons_per_instance * instance_count
        triangle_count += triangles_per_instance * instance_count
        evaluated_geometry_payload_unique_total += payload_per_instance
        evaluated_geometry_payload_total += payload_per_instance * instance_count

        evaluated_report["total_instance_vertices"] = vertices_per_instance * instance_count
        evaluated_report["total_instance_edges"] = edges_per_instance * instance_count
        evaluated_report["total_instance_polygons"] = polygons_per_instance * instance_count
        evaluated_report["total_instance_triangles"] = triangles_per_instance * instance_count
        evaluated_report["total_instance_payload_bytes"] = payload_per_instance * instance_count

    # Texture reporting follows evaluated mesh materials, including instances,
    # while shared image datablocks are counted only once.
    for material in used_materials.values():
        if not material.use_nodes or material.node_tree is None:
            continue
        for node in material.node_tree.nodes:
            if node.type != "TEX_IMAGE" or node.image is None:
                continue
            image = node.image
            if image.name in texture_images:
                continue
            texture_images[image.name] = image
            texture_resolutions.append({
                "image": image.name,
                "width": int(image.size[0]),
                "height": int(image.size[1]),
                "pixels": int(image.size[0]) * int(image.size[1]),
                "channels": int(image.channels),
                "bit_depth": int(image.depth),
                "is_float": bool(image.is_float),
                "configured_save_format": getattr(image, "file_format", None),
                "source_extension": os.path.splitext(image.filepath)[1].lower() if image.filepath else None,
                "source": image.source,
            })
            if image.source == "GENERATED":
                packed_generated = list(getattr(image, "packed_files", []))
                generated_path = bpy.path.abspath(image.filepath, library=image.library) if image.filepath else ""
                if image.packed_file is None and not packed_generated and (not generated_path or not os.path.isfile(generated_path)):
                    texture_source_warnings.append({
                        "image": image.name,
                        "source": image.source,
                        "code": "generated_texture_not_saved",
                        "message": "Generated image must be packed or saved to a file before portable game-asset export.",
                    })
                continue
            if image.source == "TILED":
                texture_source_warnings.append({
                    "image": image.name,
                    "source": image.source,
                    "code": "udim_texture_requires_baking",
                    "message": "UDIM/tiled images are not a portable glTF texture primitive; verify that the asset pipeline bakes or atlases these tiles.",
                })
                packed_files = list(getattr(image, "packed_files", []))
                if image.packed_file is not None or packed_files:
                    continue
                tile_numbers = [int(tile.number) for tile in image.tiles]
                if not image.filepath or not tile_numbers:
                    missing_texture_files.append({"image": image.name, "path": image.filepath})
                    continue
                for tile in image.tiles:
                    if getattr(tile, "is_generated_tile", False):
                        continue
                    tile_path = image.filepath.replace("<UDIM>", str(int(tile.number)))
                    resolved_path = bpy.path.abspath(tile_path, library=image.library)
                    if not os.path.isfile(resolved_path):
                        missing_texture_files.append({"image": image.name, "path": tile_path})
                continue
            if image.source in ("SEQUENCE", "MOVIE", "VIEWER"):
                texture_source_warnings.append({
                    "image": image.name,
                    "source": image.source,
                    "code": "non_static_texture_source",
                    "message": "Image sequences, movies and viewer buffers require baking to a static image before portable game-asset export.",
                })
                continue
            packed_files = list(getattr(image, "packed_files", []))
            if image.packed_file is not None or packed_files:
                continue
            if not image.filepath:
                missing_texture_files.append({"image": image.name, "path": ""})
                continue
            resolved_path = bpy.path.abspath(image.filepath, library=image.library)
            if not os.path.isfile(resolved_path):
                missing_texture_files.append({"image": image.name, "path": image.filepath})

    if non_finite_vertex_count:
        issues.append({"severity": "error", "code": "non_finite_mesh_vertices",
                       "message": f"{non_finite_vertex_count} mesh vertices contain non-finite coordinates."})
    if any(item["invalid_weight_vertex_count"] > 0 for item in skin_weight_reports):
        issues.append({
            "severity": "error",
            "code": "invalid_skin_weights",
            "message": "One or more rigged meshes contain negative or non-finite deform-bone weights."
        })
    if any(item["over_influenced_vertex_count"] > 0 for item in skin_weight_reports):
        issues.append({
            "severity": "warning",
            "code": "skin_weight_influence_limit",
            "message": "One or more vertices use more than four deform-bone influences; verify target-engine influence limits."
        })
    if any(item["non_normalized_vertex_count"] > 0 for item in skin_weight_reports):
        issues.append({
            "severity": "warning",
            "code": "non_normalized_skin_weights",
            "message": "One or more weighted vertices have deform-bone weights outside the 1.0 +/- 0.05 normalization tolerance."
        })
    if any(item["non_manifold_edge_count"] > 0 for item in topology_reports):
        issues.append({
            "severity": "warning",
            "code": "non_manifold_edges",
            "message": "One or more meshes contain edges shared by more than two polygons."
        })
    if any(item["overlap_area_ratio"] > 0.01 for item in uv_overlap_reports):
        issues.append({
            "severity": "warning",
            "code": "uv_overlap_detected",
            "message": "One or more UV layouts contain overlapping triangle area above 1% of sampled UV area."
        })
    if degenerate_polygon_count:
        issues.append({"severity": "warning", "code": "degenerate_polygons",
                       "message": f"{degenerate_polygon_count} polygons have zero or invalid area."})
    if missing_texture_files:
        issues.append({"severity": "error", "code": "missing_texture_files",
                       "message": f"{len(missing_texture_files)} referenced image texture files or UDIM tiles are not packed and cannot be found."})
    for texture_warning in texture_source_warnings:
        issues.append({
            "severity": "warning",
            "code": texture_warning["code"],
            "message": texture_warning["message"],
            "image": texture_warning["image"],
            "source": texture_warning["source"],
        })
    valid_actions = [
        action for action in bpy.data.actions
        if action.frame_range[1] > action.frame_range[0]
        and action_has_keyframes(action)
    ]
    actions = [action.name for action in valid_actions]
    available_clip_names = {name.removeprefix("CRAI_") for name in actions}
    baseline_clips = ("Idle", "Walk", "Run", "Jump", "Attack", "Hit", "Death")
    optional_combat_clips = ("Attack_1", "Attack_2", "Attack_3", "Hit_Front", "Hit_Back", "Hit_Left", "Hit_Right")
    expected_clips = baseline_clips + tuple(name for name in optional_combat_clips if name in available_clip_names)
    missing_clips = [name for name in baseline_clips if name not in available_clip_names] if require_animation else []
    animation_playback, animation_issues = (
        inspect_animation_playback(armatures, valid_actions) if require_animation else ([], [])
    )
    issues.extend(animation_issues)
    if not meshes and evaluated_instance_count_total == 0:
        issues.append({"severity": "error", "code": "no_meshes", "message": "No mesh objects or dependency-graph mesh instances were found."})
    if triangle_count <= 0:
        issues.append({"severity": "error", "code": "empty_geometry", "message": "Mesh geometry has no triangles."})
    if uv_meshes < len(meshes):
        issues.append({"severity": "warning", "code": "missing_uv", "message": "One or more mesh objects have no UV layer."})
    if material_slots == 0:
        issues.append({"severity": "warning", "code": "missing_material", "message": "No assigned material slots were found."})
    if require_rig and not armatures:
        issues.append({"severity": "error", "code": "missing_armature", "message": "Humanoid asset has no armature."})
    if require_rig and meshes and weighted_meshes == 0:
        issues.append({
            "severity": "error",
            "code": "missing_skin_weights",
            "message": "No mesh has vertices with positive weights assigned to deform bones through a valid armature modifier."
        })
    if require_rig and meshes and rigged_vertex_count == 0:
        issues.append({
            "severity": "error",
            "code": "missing_armature_binding",
            "message": "No mesh has an armature modifier bound to an armature in the scene."
        })
    if require_rig and rigged_vertex_count > weighted_vertex_count:
        issues.append({
            "severity": "warning",
            "code": "partially_unweighted_vertices",
            "message": f"{rigged_vertex_count - weighted_vertex_count} vertices on armature-bound meshes have no positive deform-bone weight."
        })
    if require_animation and missing_clips:
        issues.append({
            "severity": "error",
            "code": "missing_required_animation_clips",
            "message": "Missing or empty required animation clips: " + ", ".join(missing_clips)
        })
    report = {
        "schema_version": 1,
        "blender_version": bpy.app.version_string,
        "mesh_count": len(meshes),
        "armature_count": len(armatures),
        "triangle_count": triangle_count,
        "source_triangle_count": source_triangle_count,
        "evaluated_vertex_count": evaluated_vertex_count_total,
        "evaluated_edge_count": evaluated_edge_count_total,
        "evaluated_polygon_count": evaluated_polygon_count_total,
        "evaluated_mesh_instance_count": evaluated_instance_count_total,
        "geometry_evaluation_mode": depsgraph.mode,
        "evaluated_mesh_geometry": evaluated_mesh_reports,
        "uv_mesh_count": uv_meshes,
        "non_finite_vertex_count": non_finite_vertex_count,
        "non_finite_object_transform_count": non_finite_object_transform_count,
        "degenerate_polygon_count": degenerate_polygon_count,
        "texture_image_count": len(texture_images),
        "texture_resolutions": texture_resolutions,
        "unique_material_count": len(used_materials),
        "uv_overlap": uv_overlap_reports,
        "mesh_topology": topology_reports,
        "mesh_geometry_cost": mesh_geometry_reports,
        "geometry_payload_estimate": {
            "unique_mesh_datablock_count": len(unique_mesh_payloads),
            "estimated_source_payload_bytes": sum(
                item["estimated_geometry_payload_bytes"] for item in unique_mesh_payloads.values()
            ),
            "evaluated_unique_object_payload_bytes": evaluated_geometry_payload_unique_total,
            "evaluated_per_instance_payload_bytes": evaluated_geometry_payload_total,
            "scope": "source unique-mesh estimate plus evaluated unique-object and per-instance estimates; neither is exported GLB size or measured VRAM",
        },
        "skin_weight_quality": skin_weight_reports,
        "missing_texture_files": missing_texture_files,
        "texture_source_warnings": texture_source_warnings,
        "material_slot_count": material_slots,
        "weighted_mesh_count": weighted_meshes,
        "weighted_vertex_count": weighted_vertex_count,
        "rigged_vertex_count": rigged_vertex_count,
        "skin_weight_coverage": (
            round(weighted_vertex_count / rigged_vertex_count, 4)
            if rigged_vertex_count > 0 else 0.0
        ),
        "deform_group_count": deform_group_count,
        "animation_actions": actions,
        "animation_playback": animation_playback,
        "required_animation_clips": list(expected_clips) if require_animation else [],
        "missing_animation_clips": missing_clips,
        "issues": issues,
        "passed": not any(item["severity"] == "error" for item in issues),
        "scope": "source_mesh_topology_plus_active_depsgraph_mesh_instances_and_geometry_transform_texture_reference_skin_weights_and_evaluated_armature_pose_and_skinned_mesh_deformation_at_sampled_frames_visual_quality_glb_binary_integrity_and_target_engine_import_not_assessed"
    }
    return report

def write_report(path, require_rig=False, require_animation=False):
    report = inspect_scene(require_rig=require_rig, require_animation=require_animation)
    manifest_path = os.environ.get("CRAI_ASSET_MANIFEST")
    if manifest_path:
        with open(manifest_path, "r", encoding="utf-8") as manifest_handle:
            manifest = json.load(manifest_handle)
        parameters = manifest.get("parameters") or {}
        report["geometry_budget"] = evaluate_geometry_budget(
            evaluated_triangle_count=report["triangle_count"],
            evaluated_vertex_count=report["evaluated_vertex_count"],
            material_slot_count=report["material_slot_count"],
            budget=parameters.get("geometry_budget"),
            evaluated_meshes=report["evaluated_mesh_geometry"],
        )
        policy = (manifest.get("engineering_policy") or {}).get("graphics")
        report["engineering_policy"] = {
            "attached": isinstance(policy, str) and bool(policy.strip()),
            "source": "manifest engineering_policy.graphics",
        }
        for warning in report["geometry_budget"]["warnings"]:
            report["issues"].append({
                "severity": "warning",
                "code": "configured_geometry_budget_exceeded",
                "message": warning["message"],
                "metric": warning["metric"],
                "measured": warning["measured"],
                "limit": warning["limit"],
            })
    else:
        report["geometry_budget"] = {
            "status": "not_configured",
            "configured": {},
            "measured": {
                "evaluated_triangles": report["triangle_count"],
                "evaluated_vertices": report["evaluated_vertex_count"],
                "material_slots": report["material_slot_count"],
            },
            "warnings": [],
        }
        report["engineering_policy"] = {"attached": False, "source": "manifest unavailable"}
    with open(os.path.abspath(path), "w", encoding="utf-8") as handle:
        json.dump(report, handle, ensure_ascii=False, indent=2)
    if not report["passed"]:
        raise RuntimeError("Asset structural QA failed: " + ", ".join(
            item["code"] for item in report["issues"] if item["severity"] == "error"
        ))
    print("CRAI_ASSET_QA " + json.dumps(report, ensure_ascii=False))
    return report
