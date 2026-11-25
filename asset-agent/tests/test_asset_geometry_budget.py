import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))

from asset_geometry_budget import estimate_geometry_payload, evaluate_geometry_budget


class GeometryBudgetEstimateTests(unittest.TestCase):
    def test_estimate_accounts_for_positions_normals_uvs_and_indices(self):
        result = estimate_geometry_payload(
            vertex_count=100,
            loop_count=150,
            triangle_count=50,
            has_uv0=True,
        )
        self.assertEqual(result["position_bytes"], 1200)
        self.assertEqual(result["normal_bytes"], 1800)
        self.assertEqual(result["uv0_bytes"], 1200)
        self.assertEqual(result["index_bytes"], 600)
        self.assertEqual(result["estimated_geometry_payload_bytes"], 4800)

    def test_uv_bytes_are_zero_without_uv_layer(self):
        result = estimate_geometry_payload(
            vertex_count=3,
            loop_count=3,
            triangle_count=1,
            has_uv0=False,
        )
        self.assertEqual(result["uv0_bytes"], 0)
        self.assertEqual(result["estimated_geometry_payload_bytes"], 84)

    def test_negative_counts_are_rejected(self):
        with self.assertRaises(ValueError):
            estimate_geometry_payload(-1, 3, 1, True)

    def test_index_width_is_explicit(self):
        result = estimate_geometry_payload(3, 3, 1, True, index_bytes=2)
        self.assertEqual(result["index_bytes"], 6)

    def test_boolean_is_not_accepted_as_a_geometry_count(self):
        with self.assertRaises(ValueError):
            estimate_geometry_payload(True, 3, 1, True)

    def test_invalid_index_width_is_rejected(self):
        with self.assertRaises(ValueError):
            estimate_geometry_payload(3, 3, 1, True, index_bytes=8)


class GeometryBudgetPolicyTests(unittest.TestCase):
    def test_missing_budget_is_not_reported_as_a_pass(self):
        result = evaluate_geometry_budget(100, 50, 2, None)
        self.assertEqual(result["status"], "not_configured")
        self.assertEqual(result["warnings"], [])

    def test_exceeding_configured_budget_is_a_warning_not_a_mutation(self):
        result = evaluate_geometry_budget(
            evaluated_triangle_count=1200,
            evaluated_vertex_count=500,
            material_slot_count=3,
            budget={"max_evaluated_triangles": 1000, "max_material_slots": 2},
        )
        self.assertEqual(result["status"], "over_budget_warning")
        self.assertEqual([item["metric"] for item in result["warnings"]], [
            "evaluated_triangles", "material_slots"
        ])

    def test_empty_budget_is_not_reported_as_a_pass(self):
        result = evaluate_geometry_budget(10, 10, 1, {})
        self.assertEqual(result["status"], "not_configured")

    def test_per_object_triangle_budget_identifies_the_heaviest_mesh(self):
        result = evaluate_geometry_budget(
            evaluated_triangle_count=5000,
            evaluated_vertex_count=2000,
            material_slot_count=4,
            budget={"max_evaluated_triangles_per_object": 1000},
            evaluated_meshes=[
                {"mesh": "small", "evaluated_triangle_count_per_instance": 100},
                {"mesh": "hero_prop", "evaluated_triangle_count_per_instance": 1400},
            ],
        )
        self.assertEqual(result["warnings"][0]["mesh"], "hero_prop")
        self.assertEqual(result["warnings"][0]["measured"], 1400)

    def test_unknown_budget_key_is_rejected(self):
        with self.assertRaises(ValueError):
            evaluate_geometry_budget(10, 10, 1, {"max_polygons": 100})

    def test_boolean_budget_is_rejected(self):
        with self.assertRaises(ValueError):
            evaluate_geometry_budget(10, 10, 1, {"max_evaluated_triangles": True})
