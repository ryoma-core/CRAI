# 3D Generation Provider Adapter Decision

## Candidate: Microsoft TRELLIS.2

Official repository: https://github.com/microsoft/TRELLIS.2

The upstream project describes TRELLIS.2-4B as an image-to-3D model with PBR material support and arbitrary topology. Its README currently documents Linux-only testing and a minimum NVIDIA GPU memory requirement of 24 GB, with benchmark timings measured on H100 hardware. The main repository is MIT licensed, but individual dependencies have their own license terms.

This is a strong image-to-3D candidate, but it must not be installed blindly on the Windows Asset Agent. CRAI should run it as a separate local inference service, then exchange a bounded reference image and generated GLB through a versioned HTTP adapter. The service Linux/CUDA requirements, actual GPU VRAM, checkpoint storage, dependency licenses, and model quality must be confirmed first.

## Candidate: Tencent Hunyuan3D 2.1

Official repository: https://github.com/Tencent-Hunyuan/Hunyuan3D-2.1

The project provides an image-to-3D API server, but its model is governed by the Tencent Hunyuan 3D 2.1 Community License Agreement rather than a blanket MIT license. The model and third-party dependency licenses must be reviewed independently before commercial or redistributable use.

## Adapter contract

A provider adapter must declare provider/model/version, license identifier, runtime endpoint, and hardware profile; accept a user-approved reference image and bounded generation parameters; return a GLB plus generation metadata and optional preview; preserve prompt, input image SHA-256, model revision, seed, and output SHA-256; never write directly into the approved asset directory; hand intermediate GLB to Blender for structural QA, topology/UV cleanup, and export; and fail closed when provider identity, license metadata, or output format is missing.

## Current implementation

The Windows Agent now has an image-to-3D adapter contract and a TRELLIS.2 service implementation. Asset Studio accepts a relative reference image path inside the registered Asset Project; the Agent canonicalizes it and rejects paths that escape the project root. The Agent calls the configured provider endpoint, validates the binary GLB header/version/length and size limit, then asks Blender to import the GLB, run structural QA, render a preview, and save a .blend file.

The provider service is separate from CRAI. It must be installed in the official TRELLIS.2 Linux/WSL environment, with at least 24 GiB NVIDIA VRAM. Configure CRAI_3D_PROVIDER_URL and CRAI_3D_PROVIDER_TOKEN for the Windows Agent. The provider endpoint binds to loopback by default and requires a token when bound to a non-loopback interface. CRAI does not install model weights or Python dependencies.

Hunyuan3D remains a documented alternative, not an implemented adapter. Its Community License Agreement requires separate review.
