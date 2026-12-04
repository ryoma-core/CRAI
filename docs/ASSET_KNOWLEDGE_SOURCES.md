# CRAI Asset Generation: Knowledge Sources and Local Downloads

This document separates already-collected technical sources from the remaining asset downloads. The supplied 2026-12-04 inventory is the basis for avoiding duplicate downloads.

## Existing local sources

Knowledge root: \`D:\RYOMA-AI\Knowledge\`

Already present in the supplied inventory:
- Engineering Blender Manual: \`Sources\Engineering\Blender-Manual\`
- Bevy v0.20.1: \`Sources\Bevy\0.20.1\` with \`CRAI_SOURCE_MANIFEST.json\`
- Additional Bevy checkout: \`Sources\Bevy\bevy\`
- MPFB2 source: \`Sources\Character-Creation\mpfb2-source\`
- Blender Python API archive and extracted reference: \`Sources\Asset\Blender\Blender-Python-API.zip\` and \`Sources\Asset\Blender\Python-API\`

These sources must not be downloaded into alternate paths. The Engineering and Bevy download scripts have been removed after their outputs were confirmed.

## Remaining asset downloads

\`scripts/Download-AssetKnowledge.ps1\` is retained only for the missing MakeHuman/MPFB asset packs and manually selected Blender Studio production references. It does not clone Blender Manual or Bevy. It reuses the existing MPFB2 checkout and Blender Python API files.

The binary packs are stored outside the text-source tree:

- \`Assets\Character-Creation\MPFB-AssetPacks\`: selected MakeHuman/MPFB ZIP packs.
- \`Assets\Blender\Production-Samples\`: source notes for manually selected Blender Studio samples.

Run only when these asset packs are required:

\`\`\`powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Download-AssetKnowledge.ps1
\`\`\`

The \`-Force\` switch re-downloads existing ZIP files and should not be used unless an intentional refresh is required.

## Blender documentation

| Area | Official source | Use |
|---|---|---|
| User Manual | https://docs.blender.org/manual/en/latest/ | Modeling, sculpting, topology, UV, materials, rigging, animation, rendering, export |
| Manual source | https://projects.blender.org/blender/blender-manual | Already collected under \`Sources\Engineering\Blender-Manual\` |
| Python API 5.0 | https://docs.blender.org/api/5.0/ | Existing local archive/reference under \`Sources\Asset\Blender\` |
| glTF exporter | https://docs.blender.org/manual/en/latest/addons/import_export/scene_gltf2.html | GLB/glTF export settings |
| Rigify manual | https://docs.blender.org/manual/en/latest/addons/rigify/index.html | Meta-rig, rig generation, bones and controls |

The current primary extractor does not support HTML as an extractable source format. The API HTML bundle is therefore not automatically considered indexed Knowledge.

## Character creation and rigging

### MPFB2

- Official project: https://github.com/makehumancommunity/mpfb2
- Documentation: https://static.makehumancommunity.org/mpfb/docs.html
- Getting started: https://static.makehumancommunity.org/mpfb/docs/getting_started.html
- Rigging: https://static.makehumancommunity.org/mpfb/docs/characters/rigging.html
- Asset authoring: https://static.makehumancommunity.org/mpfb/docs/assets/asset_creation_intro.html

MPFB2 requires Blender 4.2 or newer. Install the extension through Blender Preferences > Get Extensions > search for MPFB. The existing repository is for code and documentation study, not a substitute for installing the extension.

### Blender Studio and production examples

- Training index: https://studio.blender.org/training/
- Rigging Introduction: https://studio.blender.org/training/blender-fundamentals-45-lts/blender_4-5_lts_rigging_intro/
- Creating a Skeleton: https://studio.blender.org/training/blender-fundamentals-45-lts/blender_4-5_lts_rigging_skeleton/
- Armatures: https://studio.blender.org/training/blender-2-8-fundamentals/armatures/
- Vertex Groups / Weight Painting: https://studio.blender.org/training/blender-2-8-fundamentals/vertex-groups/
- Character Library: https://studio.blender.org/characters/
- Open Movies and production files: https://studio.blender.org/films/
- Settlers: https://studio.blender.org/projects/settlers/
- Demo files: https://www.blender.org/download/demo-files/

Some Blender Studio courses and assets require a subscription. Check access and each asset's license before downloading or using it in a commercial game. Large production files are intentionally selected manually rather than bulk-downloaded.

## Reusable MPFB asset packs

The remaining downloader retrieves these selected packs into \`Assets\Character-Creation\MPFB-AssetPacks\`:

| Pack | Purpose |
|---|---|
| MakeHuman system assets | Base proxies, eyes, teeth, skins and system assets |
| Hair 01 | Hair assets |
| Poses 01 | Sitting poses |
| Faceunits 01 | Facial expression units |
| Visemes 01 / 02 | Lip-sync viseme assets |

Publisher catalog and license information: https://static.makehumancommunity.org/assets/assetpacks/

The selected packs are published by MakeHuman Community with CC0 labeling, but preserve each downloaded pack's own metadata and verify the license before redistribution. MPFB source code is GPLv3; do not confuse the add-on source license with the asset-pack license.

## Bevy integration and asset validation

The canonical project-compatible source is \`Sources\Bevy\0.20.1\`. Do not create or refresh another Bevy checkout through the Asset downloader.

- Bevy learning: https://bevy.org/learn/
- glTF loader API: https://docs.rs/bevy/latest/bevy/gltf/
- Animation API: https://docs.rs/bevy/latest/bevy/animation/
- Animation Graph API: https://docs.rs/bevy/latest/bevy/animation/graph/
- Bevy 3D examples: https://github.com/bevyengine/bevy/tree/main/examples/3d
- Bevy animation examples: https://github.com/bevyengine/bevy/tree/main/examples/animation
- Bevy asset examples: https://github.com/bevyengine/bevy/tree/main/examples/asset
- Bevy glTF examples: https://github.com/bevyengine/bevy/tree/main/examples/gltf

Validate each exported GLB in the actual game: scene hierarchy, mesh attributes, materials, texture formats, skin/joint hierarchy, animation clips, coordinate conventions and unsupported glTF extensions. A successful Blender export alone is not proof that Bevy can load and play the asset correctly.

## Ingestion boundaries

The Scanner/Extractor should ingest supported text and source formats under \`Knowledge\Sources\`. Binary models, textures, ZIP archives, videos and Blender project files remain under \`Knowledge\Assets\`; they are not text documents and should not be fed blindly to the current text extractor.

Preserve source URL, retrieval date, upstream commit/version, license, attribution and SHA-256. This workflow is for technical retrieval and reproducible production guidance, not model-weight training.
