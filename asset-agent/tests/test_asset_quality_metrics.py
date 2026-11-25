import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))

from asset_quality_metrics import (
    foot_sliding_metrics,
    lod_triangle_metrics,
    skin_weight_metrics,
    triangle_overlap_area,
    uv_overlap_metrics,
)


class AssetQualityMetricsTests(unittest.TestCase):
    def test_triangle_overlap_area_identical(self):
        triangle = ((0.0, 0.0), (1.0, 0.0), (0.0, 1.0))
        self.assertAlmostEqual(triangle_overlap_area(triangle, triangle), 0.5)

    def test_uv_overlap_detects_duplicate_island(self):
        triangle = ((0.0, 0.0), (1.0, 0.0), (0.0, 1.0))
        result = uv_overlap_metrics([(triangle, (0, 1, 2)), (triangle, (3, 4, 5))])
        self.assertEqual(result["overlap_pair_count"], 1)
        self.assertAlmostEqual(result["overlap_area_ratio"], 1.0)

    def test_uv_overlap_ignores_adjacent_topology(self):
        left = ((0.0, 0.0), (1.0, 0.0), (0.0, 1.0))
        right = ((1.0, 0.0), (1.0, 1.0), (0.0, 1.0))
        result = uv_overlap_metrics([(left, (0, 1, 2)), (right, (1, 3, 2))])
        self.assertEqual(result["overlap_pair_count"], 0)

    def test_skin_weight_metrics(self):
        result = skin_weight_metrics([[0.5, 0.5], [0.2, 0.2], [], [0.25] * 5])
        self.assertEqual(result["weighted_vertex_count"], 3)
        self.assertEqual(result["unweighted_vertex_count"], 1)
        self.assertEqual(result["over_influenced_vertex_count"], 1)
        self.assertEqual(result["non_normalized_vertex_count"], 2)

    def test_lod_triangle_reduction(self):
        result = lod_triangle_metrics([
            {"group": "mesh", "level": 0, "triangle_count": 1000, "ratio": 1.0},
            {"group": "mesh", "level": 1, "triangle_count": 500, "ratio": 0.5},
        ])
        self.assertEqual(result[1]["actual_ratio"], 0.5)
        self.assertEqual(result[1]["triangle_reduction"], 0.5)
        self.assertTrue(result[1]["within_requested_ratio_tolerance"])

    def test_foot_sliding(self):
        result = foot_sliding_metrics([(0, 0, 0), (0.2, 0, 0), (0.4, 0, 0)], 30)
        self.assertEqual(result["sliding_sample_count"], 2)
        self.assertAlmostEqual(result["sliding_distance"], 0.4)


if __name__ == "__main__":
    unittest.main()
