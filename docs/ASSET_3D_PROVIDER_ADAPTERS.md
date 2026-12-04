# 3D Generation Provider Adapter Decision

## CRAI platform boundary

CRAI's primary local inference target is the user's Windows workstation. The chat/generation LLM and embedding model run as Windows-native processes, normally exposed through loopback endpoints such as `127.0.0.1:8081` and `127.0.0.1:8082`. Linux/WSL is not a requirement or supported execution dependency for those core inference paths.

Image-to-3D providers are separate, optional asset-generation services. Their operating-system and GPU requirements must not be conflated with the CRAI chat LLM or embedding runtime. CRAI core startup, chat, retrieval, and embedding must remain usable when every optional 3D provider is disabled or unavailable.

## Candidate: Microsoft TRELLIS.2

Official repository: https://github.com/microsoft/TRELLIS.2

The upstream project describes TRELLIS.2-4B as an image-to-3D model with PBR material support and arbitrary topology. Its README documents Linux-oriented testing and a minimum NVIDIA GPU memory requirement of 24 GB. This makes it an optional external provider, not a mandatory Windows workstation dependency. Do not imply that the user's local chat LLM runs on Linux/WSL because TRELLIS.2 may require a separate provider host.

## Candidate: Tencent Hunyuan3D 2.1

Official repository: https://github.com/Tencent-Hunyuan/Hunyuan3D-2.1

The project provides an image-to-3D API server, but its model is governed by the Tencent Hunyuan 3D 2.1 Community License Agreement rather than a blanket MIT license. The model and third-party dependency licenses must be reviewed independently before commercial or redistributable use.

## Adapter contract

A provider adapter must declare provider/model/version, license identifier, runtime endpoint, and hardware profile; accept a user-approved reference image and bounded generation parameters; return a GLB plus generation metadata and optional preview; preserve prompt, input image SHA-256, model revision, seed, and output SHA-256; never write directly into the approved asset directory; hand intermediate GLB to Blender for structural QA, topology/UV cleanup, and export; and fail closed when provider identity, license metadata, or output format is missing.

## Current implementation

The Windows Agent has an image-to-3D adapter contract and a TRELLIS.2 service implementation. Asset Studio accepts a relative reference image path inside the registered Asset Project; the Agent canonicalizes it and rejects paths that escape the project root. The Agent calls the configured provider endpoint, validates the binary GLB header/version/length and size limit, then asks Blender to import the GLB, run structural QA, render a preview, and save a .blend file.

The provider service is separate from CRAI core inference. TRELLIS.2 currently requires its documented Linux/WSL environment and at least 24 GiB NVIDIA VRAM. Configure `CRAI_3D_PROVIDER_URL` and `CRAI_3D_PROVIDER_TOKEN` only when intentionally enabling this optional provider. Its endpoint binds to loopback by default and requires a token when bound to a non-loopback interface. CRAI does not install model weights or Python dependencies. The Windows-native chat/generation and embedding runtimes remain independent of this adapter.

Hunyuan3D remains a documented alternative, not an implemented adapter. Its Community License Agreement requires separate review.
