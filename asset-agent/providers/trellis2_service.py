#!/usr/bin/env python3
"""Local HTTP adapter for Microsoft's official TRELLIS.2 image-to-3D pipeline."""

import io
import json
import os
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

os.environ.setdefault("OPENCV_IO_ENABLE_OPENEXR", "1")
os.environ.setdefault("PYTORCH_CUDA_ALLOC_CONF", "expandable_segments:True")

import torch
from PIL import Image, ImageOps
from trellis2.pipelines import Trellis2ImageTo3DPipeline
import o_voxel

MAX_INPUT_BYTES = 20 * 1024 * 1024
MAX_OUTPUT_BYTES = 128 * 1024 * 1024
MODEL_ID = "microsoft/TRELLIS.2-4B"
GPU_LOCK = threading.Lock()

def load_pipeline():
    if not torch.cuda.is_available():
        raise RuntimeError("TRELLIS.2 requires a CUDA-enabled NVIDIA GPU")
    props = torch.cuda.get_device_properties(0)
    total_vram = int(props.total_memory)
    if total_vram < 24 * 1024 ** 3:
        raise RuntimeError(
            f"TRELLIS.2 official minimum is 24 GiB VRAM; detected {total_vram / 1024 ** 3:.1f} GiB"
        )
    pipeline = Trellis2ImageTo3DPipeline.from_pretrained(MODEL_ID)
    pipeline.cuda()
    return pipeline, props.name, total_vram

TOKEN = os.environ.get("CRAI_3D_PROVIDER_TOKEN", "")
HOST = os.environ.get("CRAI_3D_HOST", "127.0.0.1")
PORT = int(os.environ.get("CRAI_3D_PORT", "8090"))
if HOST not in ("127.0.0.1", "localhost", "::1") and not TOKEN:
    raise RuntimeError("Set CRAI_3D_PROVIDER_TOKEN when binding the TRELLIS.2 service to a non-loopback interface")
PIPELINE, GPU_NAME, GPU_VRAM = load_pipeline()

class Handler(BaseHTTPRequestHandler):
    server_version = "CRAI-TRELLIS2/1"

    def send_json(self, status, payload):
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def authorized(self):
        if not TOKEN:
            return True
        return self.headers.get("X-CRAI-Provider-Token", "") == TOKEN

    def do_GET(self):
        if self.path != "/health":
            self.send_json(404, {"error": "not_found"})
            return
        self.send_json(200, {
            "ready": True,
            "provider": "microsoft",
            "model": MODEL_ID,
            "gpu": GPU_NAME,
            "vram_bytes": GPU_VRAM,
        })

    def do_POST(self):
        if self.path != "/generate":
            self.send_json(404, {"error": "not_found"})
            return
        if not self.authorized():
            self.send_json(401, {"error": "unauthorized"})
            return
        content_type = self.headers.get("Content-Type", "").split(";", 1)[0].strip().lower()
        if content_type not in ("image/png", "image/jpeg", "image/webp"):
            self.send_json(415, {"error": "unsupported_image_type"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self.send_json(400, {"error": "invalid_content_length"})
            return
        if length <= 0 or length > MAX_INPUT_BYTES:
            self.send_json(413, {"error": "image_must_be_1_byte_to_20_mib"})
            return
        raw = self.rfile.read(length)
        if len(raw) != length:
            self.send_json(400, {"error": "incomplete_image_body"})
            return
        try:
            resolution = int(self.headers.get("X-CRAI-Resolution", "512"))
            decimation = int(self.headers.get("X-CRAI-Decimation-Target", "500000"))
            resolution = max(512, min(1024, resolution))
            decimation = max(100000, min(1000000, decimation))
            image = ImageOps.exif_transpose(Image.open(io.BytesIO(raw))).convert("RGB")
            image.thumbnail((resolution, resolution), Image.Resampling.LANCZOS)
        except Exception as error:
            self.send_json(400, {"error": "invalid_image_or_parameters", "detail": str(error)[:500]})
            return

        try:
            with GPU_LOCK:
                mesh = PIPELINE.run(image)[0]
                mesh.simplify(16777216)
                glb = o_voxel.postprocess.to_glb(
                    vertices=mesh.vertices,
                    faces=mesh.faces,
                    attr_volume=mesh.attrs,
                    coords=mesh.coords,
                    attr_layout=mesh.layout,
                    voxel_size=mesh.voxel_size,
                    aabb=[[-0.5, -0.5, -0.5], [0.5, 0.5, 0.5]],
                    decimation_target=decimation,
                    texture_size=2048,
                    remesh=True,
                    remesh_band=1,
                    remesh_project=0,
                    verbose=False,
                )
                with tempfile.NamedTemporaryFile(suffix=".glb", delete=False) as temp:
                    output_path = temp.name
                try:
                    glb.export(output_path, extension_webp=False)
                    with open(output_path, "rb") as handle:
                        output = handle.read(MAX_OUTPUT_BYTES + 1)
                finally:
                    try:
                        os.unlink(output_path)
                    except OSError:
                        pass
            if len(output) < 12 or len(output) > MAX_OUTPUT_BYTES or output[:4] != b"glTF":
                raise RuntimeError("Generated GLB failed size/header validation")
            declared_length = int.from_bytes(output[8:12], "little")
            if declared_length != len(output):
                raise RuntimeError("Generated GLB length header does not match output size")
            self.send_response(200)
            self.send_header("Content-Type", "model/gltf-binary")
            self.send_header("Content-Length", str(len(output)))
            self.send_header("X-CRAI-Model", MODEL_ID)
            self.end_headers()
            self.wfile.write(output)
        except Exception as error:
            self.send_json(500, {"error": "generation_failed", "detail": str(error)[:1000]})

    def log_message(self, fmt, *args):
        print("[CRAI-TRELLIS2] " + (fmt % args), flush=True)

if __name__ == "__main__":
    server = ThreadingHTTPServer((HOST, PORT), Handler)
    print(f"CRAI TRELLIS.2 service ready: http://{HOST}:{PORT} model={MODEL_ID} gpu={GPU_NAME}", flush=True)
    server.serve_forever()
