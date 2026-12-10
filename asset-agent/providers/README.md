# CRAI Asset Providers (Windows)

CRAI Asset Intelligence uses independent optional providers. All core inference and Asset Agent execution remain Windows-native. Provider services are not required for CRAI startup, chat, retrieval, or deterministic Blender jobs.

## Image Intelligence: ComfyUI

The image adapter uses a separately installed ComfyUI instance and an API-format workflow JSON. CRAI does not install ComfyUI, download model weights, or choose a model license.

The workflow must contain:
- Positive conditioning node with a text input.
- Negative conditioning node with a text input.
- Empty Latent Image node with width and height inputs.
- Sampler node with seed or noise_seed.
- Save Image output node.

Node IDs are configured explicitly because ComfyUI graphs are model-specific.

PowerShell example:

    $env:CRAI_IMAGE_HOST = "127.0.0.1"
    $env:CRAI_IMAGE_PORT = "8091"
    $env:CRAI_IMAGE_PROVIDER_TOKEN = "<random secret, 32-256 characters>"
    $env:CRAI_IMAGE_PROVIDER_URL = "http://127.0.0.1:8091"
    $env:CRAI_IMAGE_PROVIDER_MODEL = "comfyui-workflow"
    $env:CRAI_IMAGE_MODEL = "comfyui-workflow"
    $env:CRAI_IMAGE_WORKFLOW_PATH = "C:\CRAI\workflows\image_api.json"
    $env:CRAI_COMFYUI_URL = "http://127.0.0.1:8188"
    $env:CRAI_COMFYUI_POSITIVE_NODE = "6"
    $env:CRAI_COMFYUI_NEGATIVE_NODE = "7"
    $env:CRAI_COMFYUI_LATENT_NODE = "5"
    $env:CRAI_COMFYUI_SAMPLER_NODE = "3"
    $env:CRAI_COMFYUI_OUTPUT_NODE = "9"
    python .\asset-agent\providers\comfyui_image_service.py

Set the same provider token, URL, and model in the Asset Agent process environment before starting crai-asset-agent run. Never put secrets in Asset Job parameters or repository files.

Create an image_generation Asset Job. Its brief is the prompt. Parameters:
- image_kind: concept_art, texture_base_color, texture_normal, texture_roughness, texture_metallic, or texture_ao.
- resolution: 512, 768, or 1024.
- negative_prompt: optional, maximum 4 KiB.
- seed: optional unsigned 63-bit integer; omitted seeds are derived from the Job ID.

Outputs are generated-image.png and image-generation-report.json. Generated Normal/Roughness/Metallic/AO images are not automatically physically correct. Validate channel semantics and color space, then bind them through Material Intelligence before production use.

## Image-to-3D: Stable Fast 3D (experimental)

Upstream: https://github.com/Stability-AI/stable-fast-3d

Stable Fast 3D is the currently documented image-to-3D adapter for Windows. Windows support is experimental; validate the exact Windows, Python, PyTorch, CUDA runtime, NVIDIA driver, and GPU combination before enabling it. Model access is gated and the Stability AI Community License must be reviewed for the intended use.

Start the adapter from the supported Windows Python environment:

    $env:CRAI_3D_HOST = "127.0.0.1"
    $env:CRAI_3D_PORT = "8090"
    $env:CRAI_3D_PROVIDER_TOKEN = "<random secret>"
    python .\asset-agent\providers\stable_fast_3d_service.py

Configure the Asset Agent process:

    $env:CRAI_3D_PROVIDER_URL = "http://127.0.0.1:8090"
    $env:CRAI_3D_PROVIDER_MODEL = "stabilityai/stable-fast-3d"
    $env:CRAI_3D_PROVIDER_TOKEN = "<same random secret>"

The provider returns a GLB. The Blender worker performs structural QA and preview rendering; a Bevy reload check and human review remain separate gates.

## Platform and security boundary

- Keep provider services loopback-bound unless remote access is explicitly required and protected by authentication and firewall restrictions.
- Never commit provider tokens.
- Provider model weights and licenses are managed separately from CRAI.
- Provider outputs are untrusted inputs and must pass file, structure, and downstream quality validation.


The provider health response and each generated-image report include the SHA-256 fingerprint of the exact API workflow JSON used for that generation. If the workflow file changes between the Agent health check and generation, the job fails instead of silently recording mismatched provenance.
