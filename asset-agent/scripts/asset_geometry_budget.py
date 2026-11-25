"""Transparent source-mesh payload estimates; not measured GPU/VRAM usage."""


def estimate_geometry_payload(
    vertex_count,
    loop_count,
    triangle_count,
    has_uv0,
    index_bytes=4,
):
    counts = (vertex_count, loop_count, triangle_count)
    if any(not isinstance(value, int) or value < 0 for value in counts):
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
