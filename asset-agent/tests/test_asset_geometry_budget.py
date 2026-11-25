import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))

from asset_geometry_budget import estimate_geometry_payload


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
        self.assertEqual(result["estimated_source_payload_bytes"], 4800)

    def test_uv_bytes_are_zero_without_uv_layer(self):
        result = estimate_geometry_payload(
            vertex_count=3,
            loop_count=3,
            triangle_count=1,
            has_uv0=False,
        )
        self.assertEqual(result["uv0_bytes"], 0)
        self.assertEqual(result["estimated_source_payload_bytes"], 84)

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
