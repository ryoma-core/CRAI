"""Transparent mesh-geometry payload estimates; not measured GPU/VRAM usage."""


def estimate_geometry_payload(
    vertex_count,
    loop_count,
    triangle_count,
    has_uv0,
    index_bytes=4,
):
    counts = (vertex_count, loop_count, triangle_count)
    if any(type(value) is not int or value < 0 for value in counts):
        raise ValueError("Geometry counts must be non-negative integers")
    if index_bytes not in (2, 4):
        raise ValueError("index_bytes must be 2 or 4")

    position_bytes = vertex_count * 3 * 4
    # Per-loop normals conservatively represent split normals at hard edges.
    normal_bytes = loop_count * 3 * 4
    uv0_bytes = loop_count * 2 * 4 if has_uv0 else 0
    index_buffer_bytes = triangle_count * 3 * index_bytes
    return {
        "position_bytes": position_bytes,
        "normal_bytes": normal_bytes,
        "uv0_bytes": uv0_bytes,
        "index_bytes": index_buffer_bytes,
        "estimated_geometry_payload_bytes": (
            position_bytes + normal_bytes + uv0_bytes + index_buffer_bytes
        ),
        "assumptions": {
            "position_component_bytes": 4,
            "normal_component_bytes": 4,
            "uv_component_bytes": 4,
            "index_component_bytes": index_bytes,
            "normal_storage": "one float32 vec3 per mesh loop (split-normal conservative estimate)",
            "scope": "mesh geometry estimate only; excludes exporter vertex splits, tangents, colors, skinning attributes, compression, allocator overhead, staging buffers and GPU residency",
        },
    }


def evaluate_geometry_budget(
    evaluated_triangle_count,
    evaluated_vertex_count,
    material_slot_count,
    budget,
    evaluated_meshes=None,
):
    """Compare measured scene totals and per-object costs with a project budget.

    Missing budgets are reported as not configured. Exceeding a budget produces
    warnings; it never mutates or decimates source geometry.
    """
    mesh_reports = [
        item for item in (evaluated_meshes or [])
        if "evaluation_error" not in item
    ]
    largest_triangle_mesh = max(
        mesh_reports,
        key=lambda item: item.get("evaluated_triangle_count_per_instance", 0),
        default=None,
    )
    largest_vertex_mesh = max(
        mesh_reports,
        key=lambda item: item.get("evaluated_vertex_count_per_instance", 0),
        default=None,
    )
    max_triangles_per_object = (
        largest_triangle_mesh.get("evaluated_triangle_count_per_instance", 0)
        if largest_triangle_mesh else 0
    )
    max_vertices_per_object = (
        largest_vertex_mesh.get("evaluated_vertex_count_per_instance", 0)
        if largest_vertex_mesh else 0
    )
    measured = {
        "evaluated_triangles": evaluated_triangle_count,
        "evaluated_vertices": evaluated_vertex_count,
        "material_slots": material_slot_count,
        "max_evaluated_triangles_per_object": max_triangles_per_object,
        "max_evaluated_vertices_per_object": max_vertices_per_object,
        "largest_triangle_mesh": largest_triangle_mesh.get("mesh") if largest_triangle_mesh else None,
        "largest_vertex_mesh": largest_vertex_mesh.get("mesh") if largest_vertex_mesh else None,
    }

    if budget is None or budget == {}:
        return {
            "status": "not_configured",
            "configured": {},
            "measured": measured,
            "warnings": [],
        }
    if not isinstance(budget, dict):
        raise ValueError("geometry_budget must be an object")

    supported = {
        "max_evaluated_triangles": ("evaluated_triangles", evaluated_triangle_count, None),
        "max_evaluated_vertices": ("evaluated_vertices", evaluated_vertex_count, None),
        "max_material_slots": ("material_slots", material_slot_count, None),
        "max_evaluated_triangles_per_object": (
            "max_evaluated_triangles_per_object",
            max_triangles_per_object,
            largest_triangle_mesh.get("mesh") if largest_triangle_mesh else None,
        ),
        "max_evaluated_vertices_per_object": (
            "max_evaluated_vertices_per_object",
            max_vertices_per_object,
            largest_vertex_mesh.get("mesh") if largest_vertex_mesh else None,
        ),
    }
    unknown = set(budget) - set(supported)
    if unknown:
        raise ValueError("Unsupported geometry budget keys: " + ", ".join(sorted(unknown)))

    configured = {}
    warnings = []
    for key, (metric, measured_value, mesh_name) in supported.items():
        if key not in budget:
            continue
        limit = budget[key]
        if type(limit) is not int or limit <= 0:
            raise ValueError(key + " must be a positive integer")
        configured[metric] = limit
        if measured_value > limit:
            message = metric + " exceeds the project-configured budget"
            if mesh_name:
                message += " for mesh " + mesh_name
            message += "; review the asset before considering a separate LOD candidate"
            warning = {
                "metric": metric,
                "measured": measured_value,
                "limit": limit,
                "severity": "warning",
                "message": message,
            }
            if mesh_name:
                warning["mesh"] = mesh_name
            warnings.append(warning)

    return {
        "status": "within_budget" if not warnings else "over_budget_warning",
        "configured": configured,
        "measured": measured,
        "warnings": warnings,
    }
