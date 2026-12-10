from __future__ import annotations

import ast
import importlib.util
import unittest
from pathlib import Path

SERVICE_PATH = Path(__file__).resolve().parents[1] / "providers" / "comfyui_image_service.py"
SPEC = importlib.util.spec_from_file_location("crai_comfyui_image_service", SERVICE_PATH)
assert SPEC is not None and SPEC.loader is not None
SERVICE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SERVICE)


class ImageProviderContractTests(unittest.TestCase):
    def test_supported_image_kinds_cover_concept_and_pbr_outputs(self):
        self.assertEqual(
            set(SERVICE.KINDS),
            {
                "concept_art",
                "texture_base_color",
                "texture_normal",
                "texture_roughness",
                "texture_metallic",
                "texture_ao",
            },
        )

    def test_patch_node_updates_only_the_requested_workflow_input(self):
        workflow = {"6": {"inputs": {"text": "old prompt", "clip": ["1", 0]}}}

        SERVICE.patch_node(workflow, "6", "text", "new prompt")

        self.assertEqual(
            workflow["6"]["inputs"],
            {"text": "new prompt", "clip": ["1", 0]},
        )

    def test_patch_node_rejects_unknown_node(self):
        with self.assertRaisesRegex(RuntimeError, "Missing workflow node"):
            SERVICE.patch_node({}, "missing", "text", "prompt")

    def test_patch_node_rejects_unknown_input(self):
        workflow = {"5": {"inputs": {"width": 512}}}

        with self.assertRaisesRegex(RuntimeError, "has no input"):
            SERVICE.patch_node(workflow, "5", "height", 512)

    def test_material_builder_blender_script_is_valid_python_syntax(self):
        script_path = SERVICE_PATH.parents[1] / "scripts" / "create_material_builder.py"
        ast.parse(script_path.read_text(encoding="utf-8"), filename=str(script_path))


if __name__ == "__main__":
    unittest.main()


    def test_workflow_sha256_changes_when_workflow_content_changes(self):
        import tempfile

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "workflow.json"
            path.write_text('{"node":"one"}', encoding="utf-8")
            first = SERVICE.workflow_sha256(path)
            path.write_text('{"node":"two"}', encoding="utf-8")
            second = SERVICE.workflow_sha256(path)

        self.assertEqual(len(first), 64)
        self.assertNotEqual(first, second)
