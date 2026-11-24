# CRAI TRELLIS.2 Provider Adapter

This service is an optional image-to-3D provider for the Windows Asset Agent. It runs the official Microsoft TRELLIS.2-4B image-to-3D pipeline in a separate Linux/WSL Python environment and returns a GLB. It is not installed by Cargo and does not change CRAI Cargo.lock.

## Requirements

- Linux or WSL2 with NVIDIA CUDA support
- NVIDIA GPU with at least 24 GiB VRAM, matching the upstream README requirement
- The official TRELLIS.2 repository and its own setup.sh environment installed
- Model weights available from microsoft/TRELLIS.2-4B

Use the official setup instructions: https://github.com/microsoft/TRELLIS.2

## Start the service

Run this script inside the TRELLIS.2 Python environment:

    export CRAI_3D_HOST=0.0.0.0
    export CRAI_3D_PORT=8090
    export CRAI_3D_PROVIDER_TOKEN='a-long-random-secret'
    python asset-agent/providers/trellis2_service.py

Use 127.0.0.1 instead of 0.0.0.0 when the Agent can reach the service through localhost. A token is mandatory for non-loopback binding.

## Configure the Windows Asset Agent

Set the following environment variables for the Agent process:

    CRAI_3D_PROVIDER_URL=http://127.0.0.1:8090
    CRAI_3D_PROVIDER_TOKEN=a-long-random-secret

The token must match the service. Keep it out of source control and logs.

## Create an image-to-3D job

Choose Image to 3D in Asset Studio and provide a relative image path inside the registered Asset Project, for example references/teapot.png. Supported inputs are PNG, JPG/JPEG, and WebP up to 20 MiB. The Agent resolves the path and rejects traversal outside the registered project root.

The service serializes GPU inference, validates the GLB header and size, and returns a binary GLB. Blender then imports it, runs structural QA, renders a preview, and saves a .blend file. The Agent polls the backend cancellation state while waiting for generation and stops waiting/continues no further Blender work after cancellation. The current TRELLIS.2 pipeline call is not preemptible mid-kernel, so the provider may finish the current inference after the Agent disconnects. The provider output is not considered game-ready until a human reviews it and a Bevy-side reload check is performed.

## Limitations

TRELLIS.2 is image-to-3D, not text-to-3D. The image is the shape reference; the current service does not use the job brief as a text conditioning prompt. Structural QA does not prove visual quality, retopology quality, rigging, or Bevy compatibility.

## Stable Fast 3D provider (12 GiB-class GPUs)

Stable Fast 3D is an alternative image-to-3D adapter for workstations that cannot
fit the TRELLIS.2-4B provider. Its upstream README reports approximately 6 GB
VRAM for a single image at default settings. It exports textured GLB meshes and
supports triangle/quad remeshing. Windows support is explicitly experimental;
Linux/WSL2 with NVIDIA CUDA is the preferred workstation deployment.

Upstream: https://github.com/Stability-AI/stable-fast-3d

### Install the upstream model

1. Clone the official repository and follow its PyTorch/CUDA installation steps.
2. Request access to `stabilityai/stable-fast-3d` on Hugging Face and log in with a read token.
3. Install the upstream requirements, including its pinned setuptools/wheel prerequisites.
4. From the Stable Fast 3D repository root, start the CRAI adapter:

    ```bash
    export CRAI_3D_HOST=127.0.0.1
    export CRAI_3D_PORT=8090
    export CRAI_3D_PROVIDER_TOKEN='a-long-random-secret'
    python /path/to/CRAI/asset-agent/providers/stable_fast_3d_service.py
    ```

Configure the Windows Asset Agent:

    ```powershell
    $env:CRAI_3D_PROVIDER_URL = "http://127.0.0.1:8090"
    $env:CRAI_3D_PROVIDER_MODEL = "stabilityai/stable-fast-3d"
    $env:CRAI_3D_PROVIDER_TOKEN = "a-long-random-secret"
    ```

The adapter uses the same authenticated `/health` and `/generate` contract as
the TRELLIS.2 adapter. It validates the returned GLB header and declared length.
The Blender import/QA/preview/Bevy reload pipeline remains downstream and is
still required before an asset is considered game-ready.

The model is gated and distributed under the Stability AI Community License.
Obtain access and verify the license terms for the intended use before enabling
the provider. The upstream 6 GB figure is a documented default, not a guarantee
that every image, texture resolution, or concurrent workload fits in 12 GiB.

