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

## Current implementation boundary

The current Windows Agent supports local Blender/MPFB generation and deterministic scene QA. It does not yet ship a TRELLIS.2 or Hunyuan3D runtime, image upload flow, provider credentials, or image-to-3D adapter. Those integrations should be implemented only after target GPU VRAM and provider/license choice are confirmed. No model weights or new runtime dependencies are installed by CRAI.
