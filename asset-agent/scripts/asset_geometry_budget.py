"""Transparent source-mesh payload estimates; not measured GPU/VRAM usage."""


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
        "estimated_source_payload_bytes": (
            position_bytes + normal_bytes + uv0_bytes + index_buffer_bytes
        ),
        "assumptions": {
            "position_component_bytes": 4,
            "normal_component_bytes": 4,
            "uv_component_bytes": 4,
            "index_component_bytes": index_bytes,
            "normal_storage": "one float32 vec3 per mesh loop (split-normal conservative estimate)",
            "scope": "source mesh estimate only; excludes exporter vertex splits, tangents, colors, skinning attributes, compression, allocator overhead, staging buffers and GPU residency",
        },
    }


def evaluate_geometry_budget(
    evaluated_triangle_count,
    evaluated_vertex_count,
    material_slot_count,
    budget,
):
    """Compare measured scene totals with an optional project-supplied budget.

    Missing budgets are reported as not configured. Exceeding a budget produces
    warnings; it never mutates or decimates the source geometry.
    """
    if budget is None or budget == {}:
        return {
            "status": "not_configured",
            "configured": {},
            "measured": {
                "evaluated_triangles": evaluated_triangle_count,
                "evaluated_vertices": evaluated_vertex_count,
                "material_slots": material_slot_count,
            },
            "warnings": [],
        }
    if not isinstance(budget, dict):
        raise ValueError("geometry_budget must be an object")

    supported = {
        "max_evaluated_triangles": ("evaluated_triangles", evaluated_triangle_count),
        "max_evaluated_vertices": ("evaluated_vertices", evaluated_vertex_count),
        "max_material_slots": ("material_slots", material_slot_count),
    }
    unknown = set(budget) - set(supported)
    if unknown:
        raise ValueError("Unsupported geometry budget keys: " + ", ".join(sorted(unknown)))

    configured = {}
    warnings = []
    for key, (metric, measured) in supported.items():
        if key not in budget:
            continue
        limit = budget[key]
        if type(limit) is not int or limit <= 0:
            raise ValueError(key + " must be a positive integer")
        configured[metric] = limit
        if measured > limit:
            warnings.append({
                "metric": metric,
                "measured": measured,
                "limit": limit,
                "severity": "warning",
                "message": metric + " exceeds the project-configured budget; review the asset before considering a separate LOD candidate",
            })

    return {
        "status": "within_budget" if not warnings else "over_budget_warning",
        "configured": configured,
        "measured": {
            "evaluated_triangles": evaluated_triangle_count,
            "evaluated_vertices": evaluated_vertex_count,
            "material_slots": material_slot_count,
        },
        "warnings": warnings,
    }
