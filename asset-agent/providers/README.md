# CRAI Image Intelligence Provider (Windows)

The adapter uses a separately installed ComfyUI instance and an API-format workflow JSON. CRAI does not install ComfyUI, download model weights, or choose a model license.

## Configure ComfyUI

Install ComfyUI and the selected checkpoint/workflow using its official Windows instructions. Export the workflow in API format. It must contain a positive conditioning node (text input), negative conditioning node (text input), Empty Latent Image node (width/height), sampler (seed or noise_seed), and Save Image output node. Node IDs are configured explicitly because ComfyUI graphs are model-specific.

## Start the CRAI adapter

PowerShell example:

    $env:CRAI_IMAGE_HOST = "127.0.0.1"
    $env:CRAI_IMAGE_PORT = "8091"
    $env:CRAI_IMAGE_PROVIDER_TOKEN = "<random secret, 32-256 characters>"
    $env:CRAI_IMAGE_PROVIDER_URL = "http://127.0.0.1:8091"
    $env:CRAI_IMAGE_PROVIDER_MODEL = "comfyui-workflow"
    $env:CRAI_IMAGE_WORKFLOW_PATH = "C:\CRAI\workflows\image_api.json"
    $env:CRAI_COMFYUI_URL = "http://127.0.0.1:8188"
    $env:CRAI_COMFYUI_POSITIVE_NODE = "6"
    $env:CRAI_COMFYUI_NEGATIVE_NODE = "7"
    $env:CRAI_COMFYUI_LATENT_NODE = "5"
    $env:CRAI_COMFYUI_SAMPLER_NODE = "3"
    $env:CRAI_COMFYUI_OUTPUT_NODE = "9"
    python .\asset-agent\providers\comfyui_image_service.py

Set the same provider token, URL, and model in the Asset Agent process environment before starting crai-asset-agent run. Never put secrets in Asset Job parameters or repository files.

## Jobs

Create an image_generation Asset Job. The job brief is the prompt. Parameters:
- image_kind: concept_art, texture_base_color, texture_normal, texture_roughness, texture_metallic, or texture_ao.
- resolution: 512, 768, or 1024.
- negative_prompt: optional, maximum 4 KiB.
- seed: optional unsigned 63-bit integer; omitted seeds are derived from the Job ID.

Outputs are generated-image.png and image-generation-report.json. Generated Normal/Roughness/Metallic/AO images are not automatically physically correct. Validate channel semantics and color space, then bind them through Material Intelligence before production use.
