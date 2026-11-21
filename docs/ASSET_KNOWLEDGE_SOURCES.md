# CRAI Asset Generation: Knowledge Sources and Local Downloads

This file separates official documentation, implementation references, production examples, and reusable assets. It is a source manifest for CRAI Knowledge ingestion, not a claim that all sources have already been downloaded or indexed.

## Canonical local destination

The Windows workstation's configured CRAI Knowledge root is:

`%CRAI_HOME%\Knowledge`

The download script creates:

- `Blender\blender-manual`: Blender Manual source (RST/Sphinx).
- `Blender\Blender-Python-API.pdf`: generated Python API reference.
- `Blender\Production-Samples`: source notes for manually selected Blender Studio sample projects.
- `Character-Creation\mpfb2-source`: MPFB2 source and technical documentation.
- `Character-Creation\MPFB-AssetPacks`: selected MakeHuman/MPFB asset packs.
- `Bevy\README.md`: Bevy integration reference links.

Run from the CRAI repository root:

```powershell
.\scripts\Download-AssetKnowledge.ps1
```

To overwrite downloaded ZIP/PDF files:

```powershell
.\scripts\Download-AssetKnowledge.ps1 -Force
```

The script does not overwrite existing Git checkouts. Review the downloaded material and preserve its license metadata before adding it to a training or RAG corpus.

## Blender documentation

| Area | Official source | Use |
|---|---|---|
| User Manual | https://docs.blender.org/manual/en/latest/ | Modeling, sculpting, mesh editing, UV, materials, rigging, animation, rendering, export |
| Manual source | https://projects.blender.org/blender/blender-manual | Local RST source for structured indexing |
| Python API | https://docs.blender.org/api/5.0/ | Blender 5.0 API reference (matches the workstation version previously reported) |
| Python API current | https://docs.blender.org/api/current/ | Latest API reference; use only if the installed Blender version matches |
| Python API overview | https://docs.blender.org/api/4.5/info_overview.html | Embedded Python, bpy, scripts, add-ons |
| API reference usage | https://docs.blender.org/api/4.5/info_api_reference.html | bpy.data, bpy.context, bpy.types and operators |
| glTF exporter | https://docs.blender.org/manual/en/latest/addons/import_export/scene_gltf2.html | GLB/glTF export settings |
| Rigify manual | https://docs.blender.org/manual/en/latest/addons/rigify/index.html | Meta-rig, rig generation, bones, controls |
| Rigify developer docs | https://developer.blender.org/docs/features/animation/rigify/ | Rigify extension and custom rig implementation |

The download script retrieves and extracts the generated offline HTML ZIP for Blender 5.0. Note that the current primary text extractor supports Markdown/RST/plain text and source code; HTML catalog support does not by itself guarantee HTML extraction. If the installed Blender version changes, update `$BlenderApiVersion` in the script. The API reference is version-sensitive, so do not index latest docs as if they describe Blender 5.0.

## Character creation and rigging

### MPFB2 (recommended first procedural character baseline)

- Official project: https://github.com/makehumancommunity/mpfb2
- Documentation: https://static.makehumancommunity.org/mpfb/docs.html
- Getting started: https://static.makehumancommunity.org/mpfb/docs/getting_started.html
- Character modeling: https://static.makehumancommunity.org/mpfb/docs/characters/modeling.html
- Rigging: https://static.makehumancommunity.org/mpfb/docs/characters/rigging.html
- Asset authoring: https://static.makehumancommunity.org/mpfb/docs/assets/asset_creation_intro.html
- Technical code structure: https://github.com/makehumancommunity/mpfb2/blob/master/docs/code-structure.md

MPFB2 requires Blender 4.2 or newer. The current recommended installation method is Blender's Extensions platform: open Preferences, search for MPFB, and install it. The source checkout is for code/documentation study, not a substitute for installing the extension.

### Blender Studio training

- Training index: https://studio.blender.org/training/
- Free Rigging Introduction (Blender 4.5, includes CC-BY starter character): https://studio.blender.org/training/blender-fundamentals-45-lts/blender_4-5_lts_rigging_intro/
- Creating a Skeleton (free, CC-BY starter .blend): https://studio.blender.org/training/blender-fundamentals-45-lts/blender_4-5_lts_rigging_skeleton/
- Armatures (free, CC-BY lesson): https://studio.blender.org/training/blender-2-8-fundamentals/armatures/
- Vertex Groups / Weight Painting (free, CC-BY lesson): https://studio.blender.org/training/blender-2-8-fundamentals/vertex-groups/
- Rigify / CloudRig workflow introduction (free, CC-BY): https://studio.blender.org/training/blender-studio-rigging-tools/introduction/
- Character Rigging (free, CC-BY): https://studio.blender.org/training/blender-2-8-fundamentals/character-rigging/
- Toon Character Workflow: https://studio.blender.org/training/toon-character-workflow/
- Stylized Character Workflow: https://studio.blender.org/training/stylized-character-workflow/
- Character Animation: https://studio.blender.org/training/character-animation/

Some Blender Studio courses require a subscription. The free Rigging Introduction includes a downloadable Blender 4.5 starter character file. The older Character Rigging lesson is free and CC-BY. Check the access and license on each training page before using its files.

### Rigged production examples

- Blender Studio Character Library: https://studio.blender.org/characters/
- Blender Open Movies and production files: https://studio.blender.org/films/
- Settlers (free character rigs, environments and animated scenes): https://studio.blender.org/projects/settlers/
- Blender demo files: https://www.blender.org/download/demo-files/

The Character Library contains both free and subscriber-only entries. Only use entries explicitly marked free unless the user has the required access. Record each character's own license and attribution. Blender demo files include large projects; choose specific examples rather than downloading every project.

## Reusable character asset packs

The selected MPFB packs are published as CC0 on the MakeHuman Community asset-pack pages:

| Pack | Direct download | Purpose |
|---|---|---|
| MakeHuman system assets | https://files.makehumancommunity.org/asset_packs/makehuman_system_assets/makehuman_system_assets_cc0.zip | Base proxies, eyes, teeth, skins and system assets |
| Hair 01 | https://files.makehumancommunity.org/asset_packs/hair01/hair01_cc0.zip | Mostly low-poly and stylized hair |
| Poses 01 | https://files.makehumancommunity.org/asset_packs/poses01/poses01_cc0.zip | Sitting poses |
| Faceunits 01 | https://files.makehumancommunity.org/functional/faceunits01.zip | ARKit-style face units |
| Visemes 01 | https://files.makehumancommunity.org/functional/visemes01.zip | Microsoft-style visemes |
| Visemes 02 | https://files.makehumancommunity.org/functional/visemes02.zip | Meta/Oculus-style visemes |

Pack catalog and license classification: https://static.makehumancommunity.org/assets/assetpacks/

MPFB's own guide explains how to load the ZIP packs from its Apply Assets / Library Settings panel. Install the system assets pack first, restart Blender, then install the optional packs.

The MPFB source code is GPLv3 while the bundled asset/data license is CC0. Do not treat the add-on source license as the license of the generated content or asset packs. Check each pack's metadata and license before commercial redistribution.

The download script stores documentation and source-code references under `Knowledge\\Sources` so the primary Scanner can discover supported `.md`, `.rst`, `.rs`, `.py`, and related text/code files. Binary asset packs remain under `Knowledge\\Assets` and are intentionally excluded from text ingestion.\n\n## Bevy integration and validation

- Bevy learning: https://bevy.org/learn/
- glTF loader API: https://docs.rs/bevy/latest/bevy/gltf/
- Animation API: https://docs.rs/bevy/latest/bevy/animation/
- Animation Graph API: https://docs.rs/bevy/latest/bevy/animation/graph/
- Supported glTF extensions: https://docs.rs/bevy/latest/bevy/gltf/

Bevy's latest documentation may not match TEA_TIME's pinned Bevy version. Before indexing version-specific API details, inspect the game's Cargo.toml and pin the matching docs.rs version. In particular, test the actual exported GLB's skins, joint hierarchy, animation clips, materials, texture formats and unsupported glTF extensions in the game.

## Recommended Knowledge ingestion order

1. Blender Manual: modeling, topology, UV, materials, armatures, weight painting, animation, glTF.
2. Blender Python API: bpy data model, context/operators, BMesh, armature/pose APIs, export operators.
3. MPFB2 docs/source: character generation, base mesh, morph targets, clothes/hair, rigging, export.
4. Rigify docs and Blender Studio rigging lessons: rig structure, controls, deformation testing.
5. Blender Studio character assets: inspect real production rigs and asset organization.
6. Bevy version-pinned docs: glTF scene, skinning, animation playback and validation.

RAG ingestion should preserve source URL, retrieval date, source version, license, and document hash. Do not indiscriminately ingest copyrighted paid training videos or asset files as model-training data. For the initial CRAI pipeline, the purpose is technical retrieval and reproducible workflow guidance, not training model weights.
