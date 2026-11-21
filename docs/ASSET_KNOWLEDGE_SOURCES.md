# CRAI Asset Generation: Knowledge Sources and Local Downloads

This manifest separates indexable technical references from binary production assets. Downloaded files are not considered indexed until the CRAI Scanner, Extractor, Chunker, Embedding and Generation activation steps have completed.

## Canonical local destination

The confirmed Windows Knowledge root is:

`D:\RYOMA-AI\Knowledge`

The script writes indexable text and source code under `Sources`:

- `Sources\Blender\blender-manual`: Blender Manual source (RST/Sphinx).
- `Sources\Character-Creation\mpfb2-source`: MPFB2 source and technical docs.
- `Sources\Bevy\bevy`: sparse Bevy checkout with 3D, animation, asset and glTF examples plus selected engine crates.
- `Sources\Bevy\README.md`: official Bevy documentation links and version-pinning note.

Large binary downloads are deliberately kept outside the text-ingestion tree:

- `Assets\Blender\Blender-Python-API-5.0.zip` and extracted HTML API reference.
- `Assets\Character-Creation\MPFB-AssetPacks`: selected MakeHuman/MPFB ZIP packs.
- `Assets\Blender\Production-Samples`: source notes for manually selected Blender Studio samples.

Run from the CRAI repository root:

```powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Download-AssetKnowledge.ps1
```

The default root is explicitly `D:\RYOMA-AI\Knowledge`, independent of `CRAI_HOME` and any stale machine-level environment variable. To select another location intentionally:

```powershell
.\scripts\Download-AssetKnowledge.ps1 -KnowledgeRoot 'E:\CRAI-Data\Knowledge'
```

To re-download existing ZIP files:

```powershell
.\scripts\Download-AssetKnowledge.ps1 -Force
```

The script does not overwrite existing Git checkouts. Bevy uses a shallow, blob-filtered sparse checkout to avoid cloning unrelated engine content. Existing repositories are left untouched; update them explicitly with Git when needed.

## Blender documentation

| Area | Official source | Use |
|---|---|---|
| User Manual | https://docs.blender.org/manual/en/latest/ | Modeling, sculpting, topology, UV, materials, rigging, animation, rendering, export |
| Manual source | https://projects.blender.org/blender/blender-manual | Local RST/Sphinx source for indexing |
| Python API 5.0 | https://docs.blender.org/api/5.0/ | API reference matching the previously reported Blender 5.0.1 workstation |
| glTF exporter | https://docs.blender.org/manual/en/latest/addons/import_export/scene_gltf2.html | GLB/glTF export settings |
| Rigify manual | https://docs.blender.org/manual/en/latest/addons/rigify/index.html | Meta-rig, rig generation, bones and controls |

The script downloads the generated offline HTML ZIP for Blender 5.0. The current primary extractor does not support HTML as an extractable source format, so the HTML bundle remains under `Assets` and is not falsely presented as indexed Knowledge. If the installed Blender version changes, update `$BlenderApiVersion` in the script.

## Character creation and rigging

### MPFB2

- Official project: https://github.com/makehumancommunity/mpfb2
- Documentation: https://static.makehumancommunity.org/mpfb/docs.html
- Getting started: https://static.makehumancommunity.org/mpfb/docs/getting_started.html
- Rigging: https://static.makehumancommunity.org/mpfb/docs/characters/rigging.html
- Asset authoring: https://static.makehumancommunity.org/mpfb/docs/assets/asset_creation_intro.html

MPFB2 requires Blender 4.2 or newer. Install the extension through Blender Preferences > Get Extensions > search for MPFB. The downloaded repository is for code and documentation study, not a substitute for installing the extension.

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

The script downloads these selected packs into `Assets\Character-Creation\MPFB-AssetPacks`:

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

- Bevy learning: https://bevy.org/learn/
- glTF loader API: https://docs.rs/bevy/latest/bevy/gltf/
- Animation API: https://docs.rs/bevy/latest/bevy/animation/
- Animation Graph API: https://docs.rs/bevy/latest/bevy/animation/graph/
- Bevy 3D examples: https://github.com/bevyengine/bevy/tree/main/examples/3d
- Bevy animation examples: https://github.com/bevyengine/bevy/tree/main/examples/animation
- Bevy asset examples: https://github.com/bevyengine/bevy/tree/main/examples/asset
- Bevy glTF examples: https://github.com/bevyengine/bevy/tree/main/examples/gltf

The sparse checkout contains source examples and selected implementation crates. Latest docs may not match TEA_TIME's pinned Bevy version. Inspect the game's Cargo.toml and pin docs.rs and source refs to that exact version before relying on API compatibility.

Validate each exported GLB in the actual game: scene hierarchy, mesh attributes, materials, texture formats, skin/joint hierarchy, animation clips, coordinate conventions and unsupported glTF extensions. A successful Blender export alone is not proof that Bevy can load and play the asset correctly.

## Ingestion boundaries and order

The Scanner/Extractor should ingest supported text and source formats under `Knowledge\Sources`, including Markdown, RST, Rust, Python and other supported source extensions. Binary models, textures, ZIP archives, videos and Blender project files remain under `Knowledge\Assets`; they are not text documents and should not be fed blindly to the current text extractor.

Recommended order:
1. Blender Manual and version-matched Python/API references.
2. MPFB2 docs and source.
3. Rigging/weight-painting references and production examples with clear licenses.
4. Bevy version-pinned asset, glTF and animation examples.
5. Only then evaluate binary assets separately for preview, metadata extraction, licensing and asset indexing.

Preserve source URL, retrieval date, upstream commit/version, license, attribution and SHA-256. This workflow is for technical retrieval and reproducible production guidance, not model-weight training. Paid/copyrighted training content must not be bulk-downloaded or redistributed.
