#!/usr/bin/env python3
"""Authenticated CRAI adapter for Stability AI's official Stable Fast 3D pipeline."""

import io
import json
import os
import sys
import tempfile
import threading
from contextlib import nullcontext
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# The adapter is launched from the upstream Stable Fast 3D repository root.
# Add that root explicitly because Python sets sys.path[0] to this adapter's directory.
upstream_root = Path.cwd()
if (upstream_root / "sf3d").is_dir():
    sys.path.insert(0, str(upstream_root))

import torch
from PIL import Image, ImageOps
import rembg
from sf3d.system import SF3D
from sf3d.utils import remove_background, resize_foreground

MAX_INPUT_BYTES = 20 * 1024 * 1024
MAX_OUTPUT_BYTES = 128 * 1024 * 1024
MODEL_ID = "stabilityai/stable-fast-3d"


def bounded_env_int(name, default, minimum, maximum):
    try:
        value = int(os.environ.get(name, str(default)))
    except (TypeError, ValueError):
        return default
    return max(minimum, min(maximum, value))


# One full request (decode, preprocess, GPU inference, export) at a time by
# default. Excess requests receive 503 instead of accumulating in CPU/RAM.
MAX_CONCURRENT_REQUESTS = bounded_env_int("CRAI_3D_MAX_CONCURRENT_REQUESTS", 1, 1, 4)
MAX_HTTP_THREADS = bounded_env_int("CRAI_3D_MAX_HTTP_THREADS", 4, 1, 32)
REQUEST_SLOTS = threading.BoundedSemaphore(MAX_CONCURRENT_REQUESTS)
GPU_LOCK = threading.Lock()


def load_pipeline():
    device = "cuda" if torch.cuda.is_available() else "cpu"
    gpu_name = "CPU"
    vram_bytes = 0
    if device == "cuda":
        props = torch.cuda.get_device_properties(0)
        gpu_name = props.name
        vram_bytes = int(props.total_memory)

    model = SF3D.from_pretrained(
        MODEL_ID,
        config_name="config.yaml",
        weight_name="model.safetensors",
    )
    model.to(device)
    model.eval()
    return model, device, gpu_name, vram_bytes


TOKEN = os.environ.get("CRAI_3D_PROVIDER_TOKEN", "")
HOST = os.environ.get("CRAI_3D_HOST", "127.0.0.1")
PORT = int(os.environ.get("CRAI_3D_PORT", "8090"))
if HOST not in ("127.0.0.1", "localhost", "::1") and not TOKEN:
    raise RuntimeError(
        "Set CRAI_3D_PROVIDER_TOKEN when binding Stable Fast 3D to a non-loopback interface"
    )

MODEL, DEVICE, GPU_NAME, GPU_VRAM = load_pipeline()
REMBG_SESSION = rembg.new_session()


class BoundedThreadingHTTPServer(ThreadingHTTPServer):
    """Bound handler threads so overload cannot create an unbounded thread pool."""

    daemon_threads = True

    def __init__(self, server_address, request_handler, max_workers):
        self._thread_slots = threading.BoundedSemaphore(max_workers)
        super().__init__(server_address, request_handler)

    def process_request(self, request, client_address):
        if not self._thread_slots.acquire(blocking=False):
            try:
                crlf = bytes((13, 10))
                request.sendall(
                    b"HTTP/1.1 503 Service Unavailable" + crlf
                    + b"Retry-After: 15" + crlf
                    + b"Content-Length: 0" + crlf
                    + b"Connection: close" + crlf + crlf
                )
            except OSError:
                pass
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except Exception:
            self._thread_slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._thread_slots.release()


class Handler(BaseHTTPRequestHandler):
    server_version = "CRAI-StableFast3D/1"

    def send_json(self, status, payload, extra_headers=None):
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        for name, value in (extra_headers or {}).items():
            self.send_header(name, value)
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
            "provider": "stability-ai",
            "model": MODEL_ID,
            "device": DEVICE,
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
        if not REQUEST_SLOTS.acquire(blocking=False):
            self.send_json(503, {
                "error": "provider_busy",
                "retry_after_seconds": 15,
            }, {"Retry-After": "15"})
            return

        try:
            raw = self.rfile.read(length)
            if len(raw) != length:
                self.send_json(400, {"error": "incomplete_image_body"})
                return


            try:
                resolution = int(self.headers.get("X-CRAI-Resolution", "1024"))
                vertex_count = int(self.headers.get("X-CRAI-Decimation-Target", "500000"))
                remesh = self.headers.get("X-CRAI-Remesh", "none")
                resolution = max(512, min(2048, resolution))
                vertex_count = max(100000, min(1000000, vertex_count))
                if remesh not in ("none", "triangle", "quad"):
                    raise ValueError("remesh must be none, triangle, or quad")
                image = ImageOps.exif_transpose(Image.open(io.BytesIO(raw))).convert("RGBA")
                image = remove_background(image, REMBG_SESSION)
                image = resize_foreground(image, 0.85)
            except Exception as error:
                self.send_json(400, {"error": "invalid_image_or_parameters", "detail": str(error)[:500]})
                return

            try:
                with GPU_LOCK, torch.no_grad():
                    autocast = (
                        torch.autocast(device_type="cuda", dtype=torch.bfloat16)
                        if DEVICE == "cuda" else nullcontext()
                    )
                    with autocast:
                        mesh, _ = MODEL.run_image(
                            [image],
                            bake_resolution=resolution,
                            remesh=remesh,
                            vertex_count=vertex_count,
                        )
                    with tempfile.TemporaryDirectory(prefix="crai-sf3d-") as directory:
                        output_path = os.path.join(directory, "asset.glb")
                        mesh.export(output_path, include_normals=True)
                        with open(output_path, "rb") as handle:
                            output = handle.read(MAX_OUTPUT_BYTES + 1)

                if len(output) < 12 or len(output) > MAX_OUTPUT_BYTES or output[:4] != b"glTF":
                    raise RuntimeError("Generated GLB failed size/header validation")
                version = int.from_bytes(output[4:8], "little")
                declared_length = int.from_bytes(output[8:12], "little")
                if version != 2 or declared_length != len(output):
                    raise RuntimeError("Generated GLB version or declared length is invalid")

                self.send_response(200)
                self.send_header("Content-Type", "model/gltf-binary")
                self.send_header("Content-Length", str(len(output)))
                self.send_header("X-CRAI-Model", MODEL_ID)
                self.end_headers()
                self.wfile.write(output)
            except Exception as error:
                self.send_json(500, {"error": "generation_failed", "detail": str(error)[:1000]})

        finally:
            REQUEST_SLOTS.release()

    def log_message(self, fmt, *args):
        print("[CRAI-StableFast3D] " + (fmt % args), flush=True)


if __name__ == "__main__":
    server = BoundedThreadingHTTPServer((HOST, PORT), Handler, MAX_HTTP_THREADS)
    print(
        f"CRAI Stable Fast 3D service ready: http://{HOST}:{PORT} "
        f"model={MODEL_ID} device={DEVICE} gpu={GPU_NAME} "
        f"request_slots={MAX_CONCURRENT_REQUESTS} http_threads={MAX_HTTP_THREADS}",
        flush=True,
    )
    server.serve_forever()
