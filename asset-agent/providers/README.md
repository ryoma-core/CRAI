# CRAI Image-to-3D Provider (Windows)

CRAI's local Asset Agent and all core inference run on Windows. Image-to-3D is an optional specialist capability and is not required for CRAI startup, chat, retrieval, embedding, Blender workflows, or Bevy integration.

## Stable Fast 3D (experimental Windows support)

Upstream: https://github.com/Stability-AI/stable-fast-3d

Stable Fast 3D is the only image-to-3D adapter currently documented for Windows use. Upstream Windows support is experimental; do not assume compatibility. Validate the exact Windows version, Python, PyTorch, CUDA toolkit/runtime, NVIDIA driver, and GPU before enabling it. The upstream README reports approximately 6 GB VRAM for a single image at default settings; actual memory use varies with image and settings.

The model is gated and distributed under the Stability AI Community License. Obtain model access and review the license for the intended use before enabling the provider.

### Install and start

Follow the official repository installation instructions and request access to `stabilityai/stable-fast-3d` on Hugging Face. Start the CRAI adapter from the supported Windows Python environment:

```powershell
$env:CRAI_3D_HOST = "127.0.0.1"
$env:CRAI_3D_PORT = "8090"
$env:CRAI_3D_PROVIDER_TOKEN = "a-long-random-secret"
python .\asset-agent\providers\stable_fast_3d_service.py
```

Configure the Windows Asset Agent:

```powershell
$env:CRAI_3D_PROVIDER_URL = "http://127.0.0.1:8090"
$env:CRAI_3D_PROVIDER_MODEL = "stabilityai/stable-fast-3d"
$env:CRAI_3D_PROVIDER_TOKEN = "a-long-random-secret"
```

Keep the service loopback-bound unless remote access is intentionally configured with authentication and firewall restrictions. Never commit provider tokens.

The adapter uses the authenticated `/health` and `/generate` contract, validates the returned GLB header and declared length, and passes the result to Blender for structural QA, preview rendering, and project export. Structural QA does not establish visual quality, retopology quality, rigging quality, or Bevy compatibility. A Bevy-side reload check and human review are still required.

## Platform boundary

- CRAI generation LLM and embedding inference: Windows-native.
- CRAI Backend, Frontend, and Asset Agent local execution: Windows.
- Blender and Bevy asset validation: Windows workstation.
- Image-to-3D provider: optional Windows process, enabled only after local compatibility validation.
- Linux, WSL, and Linux-only model services are not supported runtime targets or dependencies.
