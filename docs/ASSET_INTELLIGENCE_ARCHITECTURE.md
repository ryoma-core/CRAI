# CRAI Asset Intelligence Architecture

## Goal
Asset Intelligence is the top-level, user-supervised system for producing, validating, versioning, and promoting game assets. It owns workflow orchestration and provenance; specialist subsystems own bounded responsibilities.

## Target structure
- Image Intelligence: Text-to-Image, Concept Art, Texture Generation, PBR Maps (Base Color, Normal, Roughness, Metallic, Ambient Occlusion).
- 3D Intelligence: Static Prop, Humanoid, Image-to-3D, Modular Environment.
- Material Intelligence: UV Mapping, Material Builder, Texture Binding, Material QA.
- Asset Pipeline: Blender Automation, GLB Export, Asset QA, Bevy Validation.
- Asset Archive: images, textures, meshes, Blender sources, materials, reports, revisions, and final promoted assets.

## Existing implementation baseline
| Capability | State |
|---|---|
| Asset Project, approval-gated Job Queue, Windows Agent | Existing |
| Blender static props, humanoid, modular environment, animation and mesh workers | Existing |
| Image-to-3D | Experimental Stable Fast 3D adapter |
| UV atlas and baked Base Color, Roughness, Metallic, Normal | Existing Blender texture_atlas worker |
| Asset QA and GLB validation | Existing |
| Bevy reload validation | Existing |
| Text-to-Image, Concept Art, generated PBR map images | Initial approval-gated Image Intelligence jobs implemented; provider runtime validation pending |
| Material Builder, UV generation, PBR texture binding and QA | Initial Blender worker implemented; Windows runtime validation pending |
| Asset Archive view over project-scoped immutable job artifacts | Initial UI catalog; backed by existing asset_artifacts metadata, no duplicate blob store |
| Cross-job asset records, semantic tags, independent revision lifecycle, and image-only promotion | Not yet implemented |

## Image Intelligence provider boundary
The Windows Asset Agent calls an authenticated local provider:
- GET /health returns ready=true and the configured model identity.
- POST /generate accepts request_id, prompt, negative_prompt, image_kind, resolution, and seed.
- Success returns a PNG body with X-CRAI-Model and X-CRAI-Seed headers.
- Image jobs are independent of Blender and do not block CRAI startup or existing 3D jobs.
- The ComfyUI adapter uses an API-format workflow JSON and explicit node IDs for positive/negative prompt, latent dimensions, sampler seed, and output image.

Supported image_kind values: concept_art, texture_base_color, texture_normal, texture_roughness, texture_metallic, texture_ao.

The provider adds kind-specific prompt constraints. Generated Normal/Roughness/Metallic/AO images are not guaranteed physically correct. Validate channel semantics, color space, UV alignment, range, seams, and material compatibility before production use. Image generation does not itself bind images to Blender materials.

## Asset Pipeline integration rules
1. Every generated or modified asset is an approval-gated Asset Job.
2. Provider processes are optional and must not block CRAI startup, chat, retrieval, or existing Blender jobs.
3. Outputs stay beneath the registered Asset Project .crai/jobs/<job-id> directory.
4. Retry removes stale outputs before generation.
5. Provider tokens are environment-only and never enter job parameters, reports, or repository files.
6. Preserve provider/model, workflow SHA-256, seed, dimensions, prompt, output hash, and image kind.
7. Image job success means generation and artifact integrity checks passed, not that visual/material correctness is established.
8. Material binding, UV QA, GLB export, and Bevy validation remain downstream gates.

## Windows ComfyUI adapter
See asset-agent/providers/README.md and asset-agent/providers/comfyui_image_service.py. The provider binds to loopback by default, requires a token, and forwards generation to a separately installed ComfyUI server. Workflow JSON is user-supplied and model-specific. CRAI does not download weights, execute arbitrary workflows from chat input, or silently install dependencies.

## Next stages
1. Material Intelligence: validate source meshes and UVs; build deterministic Principled BSDF materials; bind maps with explicit sRGB/non-color interpretation; run structural and image QA.
2. Asset Archive: create project-scoped asset records independent of one job's artifact list, preserving revisions and lineage without unnecessary blob copies.
3. End-to-end path: image generation → image-to-3D or Blender mesh → UV/material binding → GLB export → independent Bevy reload.
4. Expand QA with deterministic image checks (dimensions, channels, ranges, alpha, UV coverage, seam checks) and human visual approval.


## Asset Archive initial view

The Asset Studio now presents an Asset Archive view by aggregating the latest project-scoped job artifact metadata returned by the existing jobs API. It reuses the immutable per-upload artifact blobs and SHA-256 integrity metadata rather than copying files into a second store. This first view is intentionally a derived catalog; durable asset identity, semantic tags, cross-job lineage, and image-only promotion remain future work.


## Material Intelligence initial worker

The standalone material_builder job and Asset Pipeline E2E worker use a reviewed Blender script to:
- Resolve source .blend and texture inputs beneath the registered Asset Project root.
- Preserve existing UVs or generate a dedicated CRAI_MaterialUV using Smart UV Project.
- Load Base Color as sRGB and Normal/Roughness/Metallic/AO as Non-Color.
- Require matching map dimensions and pack image assets into the .blend.
- Build a Principled BSDF material, bind available maps, run existing asset QA, render a preview, save .blend, and export GLB.

This first pass performs structural and UV-presence checks. It does not prove texture seam quality, tangent-space convention correctness, or perceptual material quality; those remain separate QA work.
