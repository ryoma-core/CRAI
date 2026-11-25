import math


def triangle_area_2d(triangle):
    a, b, c = triangle
    return abs((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])) * 0.5


def _cross(a, b, point):
    return (b[0] - a[0]) * (point[1] - a[1]) - (b[1] - a[1]) * (point[0] - a[0])


def _clip_polygon(subject, clip_triangle, epsilon=1e-10):
    orientation = 1.0 if _cross(clip_triangle[0], clip_triangle[1], clip_triangle[2]) >= 0 else -1.0
    output = list(subject)
    for edge_index in range(3):
        edge_a = clip_triangle[edge_index]
        edge_b = clip_triangle[(edge_index + 1) % 3]
        source = output
        output = []
        if not source:
            break
        previous = source[-1]
        previous_inside = orientation * _cross(edge_a, edge_b, previous) >= -epsilon
        for current in source:
            current_inside = orientation * _cross(edge_a, edge_b, current) >= -epsilon
            if current_inside != previous_inside:
                dx = current[0] - previous[0]
                dy = current[1] - previous[1]
                edge_dx = edge_b[0] - edge_a[0]
                edge_dy = edge_b[1] - edge_a[1]
                denominator = dx * edge_dy - dy * edge_dx
                if abs(denominator) > epsilon:
                    t = ((edge_a[0] - previous[0]) * edge_dy -
                         (edge_a[1] - previous[1]) * edge_dx) / denominator
                    output.append((previous[0] + t * dx, previous[1] + t * dy))
            if current_inside:
                output.append(current)
            previous = current
            previous_inside = current_inside
    return output


def _polygon_area(points):
    if len(points) < 3:
        return 0.0
    return abs(sum(
        points[index][0] * points[(index + 1) % len(points)][1] -
        points[(index + 1) % len(points)][0] * points[index][1]
        for index in range(len(points))
    )) * 0.5


def triangle_overlap_area(left, right):
    if triangle_area_2d(left) <= 1e-12 or triangle_area_2d(right) <= 1e-12:
        return 0.0
    return _polygon_area(_clip_polygon(left, right))


def uv_overlap_metrics(triangles, max_triangles=30000, grid_resolution=32):
    count = len(triangles)
    if count < 2:
        return {"triangle_count": count, "sampled": False, "overlap_pair_count": 0,
                "overlap_area_ratio": 0.0, "uv_area": sum(triangle_area_2d(t[0]) for t in triangles)}
    sampled = count > max_triangles
    if sampled:
        stride = math.ceil(count / max_triangles)
        triangles = triangles[::stride][:max_triangles]
    areas = [triangle_area_2d(item[0]) for item in triangles]
    total_area = sum(areas)
    if total_area <= 1e-12:
        return {"triangle_count": len(triangles), "sampled": sampled, "overlap_pair_count": 0,
                "overlap_area_ratio": 0.0, "uv_area": total_area}

    buckets = {}
    large = []
    cell_size = 1.0 / max(1, grid_resolution)
    for index, (triangle, vertex_ids) in enumerate(triangles):
        min_x = math.floor(min(point[0] for point in triangle) / cell_size)
        max_x = math.floor(max(point[0] for point in triangle) / cell_size)
        min_y = math.floor(min(point[1] for point in triangle) / cell_size)
        max_y = math.floor(max(point[1] for point in triangle) / cell_size)
        cells = (max_x - min_x + 1) * (max_y - min_y + 1)
        if cells > 128:
            large.append(index)
            continue
        for x in range(min_x, max_x + 1):
            for y in range(min_y, max_y + 1):
                buckets.setdefault((x, y), []).append(index)

    candidates = set()
    for members in buckets.values():
        if len(members) > 1:
            for offset, left in enumerate(members):
                for right in members[offset + 1:]:
                    candidates.add((left, right) if left < right else (right, left))
    if large:
        for left in large:
            for right in range(len(triangles)):
                if left != right:
                    candidates.add((min(left, right), max(left, right)))

    overlap_area = 0.0
    overlap_pairs = 0
    for left_index, right_index in candidates:
        left, left_vertices = triangles[left_index]
        right, right_vertices = triangles[right_index]
        if max(point[0] for point in left) < min(point[0] for point in right) or max(point[0] for point in right) < min(point[0] for point in left):
            continue
        if max(point[1] for point in left) < min(point[1] for point in right) or max(point[1] for point in right) < min(point[1] for point in left):
            continue
        area = triangle_overlap_area(left, right)
        if area > 1e-10:
            overlap_area += area
            overlap_pairs += 1
    return {
        "triangle_count": len(triangles),
        "sampled": sampled,
        "overlap_pair_count": overlap_pairs,
        "overlap_area_ratio": round(min(1.0, (2.0 * overlap_area) / total_area), 6),
        "uv_area": round(total_area, 6),
    }


def skin_weight_metrics(vertex_weights, max_influences=4):
    total = len(vertex_weights)
    weighted = 0
    unweighted = 0
    invalid = 0
    over_influenced = 0
    non_normalized = 0
    maximum = 0
    for weights in vertex_weights:
        valid = [float(value) for value in weights if math.isfinite(float(value)) and float(value) > 0.0]
        if any(not math.isfinite(float(value)) or float(value) < 0.0 for value in weights):
            invalid += 1
        influence_count = len(valid)
        maximum = max(maximum, influence_count)
        if influence_count == 0:
            unweighted += 1
            continue
        weighted += 1
        if influence_count > max_influences:
            over_influenced += 1
        if abs(sum(valid) - 1.0) > 0.05:
            non_normalized += 1
    return {
        "vertex_count": total,
        "weighted_vertex_count": weighted,
        "unweighted_vertex_count": unweighted,
        "invalid_weight_vertex_count": invalid,
        "over_influenced_vertex_count": over_influenced,
        "non_normalized_vertex_count": non_normalized,
        "maximum_influences": maximum,
        "weight_coverage": round(weighted / total, 6) if total else 0.0,
    }


def lod_triangle_metrics(entries):
    grouped = {}
    for entry in entries:
        grouped.setdefault(entry["group"], []).append(entry)
    results = []
    for group, values in grouped.items():
        ordered = sorted(values, key=lambda item: item["level"])
        baseline = ordered[0]["triangle_count"] if ordered else 0
        for item in ordered:
            count = item["triangle_count"]
            results.append({
                "group": group,
                "level": item["level"],
                "triangle_count": count,
                "requested_ratio": item["ratio"],
                "actual_ratio": round(count / baseline, 6) if baseline else 0.0,
                "triangle_reduction": round(1.0 - count / baseline, 6) if baseline else 0.0,
                "within_requested_ratio_tolerance": (
                    item["level"] == 0 or
                    (count / baseline) <= float(item["ratio"]) + 0.15
                ) if baseline else False,
            })
    return results


def foot_sliding_metrics(samples, fps, ground_tolerance=0.08, speed_threshold=0.12):
    if fps <= 0 or len(samples) < 2:
        return {"sample_count": len(samples), "contact_sample_count": 0,
                "sliding_sample_count": 0, "sliding_distance": 0.0,
                "max_contact_speed": 0.0, "sliding_ratio": 0.0}
    ground = min(sample[2] for sample in samples)
    contact = 0
    sliding = 0
    distance = 0.0
    max_speed = 0.0
    for previous, current in zip(samples, samples[1:]):
        dx = current[0] - previous[0]
        dy = current[1] - previous[1]
        dz = current[2] - previous[2]
        speed = math.sqrt(dx * dx + dy * dy + dz * dz) * fps
        grounded = min(previous[2], current[2]) <= ground + ground_tolerance and abs(dz) * fps <= speed_threshold
        if grounded:
            contact += 1
            max_speed = max(max_speed, speed)
            if speed > speed_threshold:
                sliding += 1
                distance += math.sqrt(dx * dx + dy * dy)
    return {
        "sample_count": len(samples),
        "contact_sample_count": contact,
        "sliding_sample_count": sliding,
        "sliding_distance": round(distance, 6),
        "max_contact_speed": round(max_speed, 6),
        "sliding_ratio": round(sliding / contact, 6) if contact else 0.0,
    }
