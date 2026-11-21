# Graphics Harness Knowledge Sources

## Purpose

This manifest defines public technical sources for the CRAI Graphics Harness. It is a curated acquisition plan, not a claim that these sources have already been downloaded or indexed on the user's workstation.

Prefer official documentation and source repositories. Before mirroring any repository or asset into a local Knowledge directory, record the exact upstream revision, license, retrieval date and SHA-256. Re-check the license of every submodule, model weight, sample file and bundled asset independently.

## Primary technical sources

| Topic | Source | Intended use | Ingestion boundary |
|---|---|---|---|
| Blender Manual | https://docs.blender.org/manual/en/latest/ | Modeling, sculpting, UV, materials, rigging, animation, rendering and export | Prefer the RST/Sphinx source checkout already described in ASSET_KNOWLEDGE_SOURCES |
| Blender Python API | https://docs.blender.org/api/5.0/ | Deterministic scene inspection and authoring automation for Blender 5.0.x | HTML bundle remains under Assets unless an HTML-capable extractor is introduced |
| Blender Manual source | https://projects.blender.org/blender/blender-manual | Versioned manual source | Pin a release/commit; do not rely on latest for a pinned workstation |
| Blender source | https://projects.blender.org/blender/blender | Application behavior, data model and implementation details | Source-code ingestion only; preserve GPL license and upstream revision |
| Model Context Protocol | https://modelcontextprotocol.io/ | Tool discovery, schemas, invocation and transport concepts | Documentation only; MCP is not a security boundary |
| Blender MCP example | https://github.com/ahujasid/blender-mcp | Study a public Blender tool-server integration pattern | Inspect repository license, dependencies and current maintenance before mirroring or executing |

## Existing CRAI sources to reuse

- `docs/ASSET_KNOWLEDGE_SOURCES.md`: Blender Manual, Blender Python API, MPFB2, Bevy, asset packs and ingestion boundaries.
- `scripts/Download-AssetKnowledge.ps1`: existing downloader for Blender Manual, MPFB2 and sparse Bevy source.
- `docs/ASSET_GENERATION_ENGINE.md`: current asset pipeline, worker design, security model and implementation gaps.
- `docs/GAME_STUDIO_INTEGRATION.md`: CRAI-native adaptation of specialist roles and staged workflows.
- `docs/GRAPHICS_HARNESS_ARCHITECTURE.md`: target harness responsibilities and integration boundaries.
- `docs/GRAPHICS_SKILL_CATALOG.yaml`: versioned skill definitions and contracts.
- `docs/GRAPHICS_HARNESS_EVALUATION.md`: deterministic and visual evaluation requirements.

## Recommended Knowledge layout

Keep text/code references separate from binary artifacts:

```text
Knowledge/
├── Sources/
│   ├── Graphics/
│   │   ├── Agent-Harness/
│   │   │   ├── Architecture/
│   │   │   └── MCP/
│   │   ├── Blender/
│   │   │   ├── Manual/
│   │   │   ├── Python-API/
│   │   │   ├── Modeling/
│   │   │   ├── Materials/
│   │   │   ├── UV/
│   │   │   ├── Rigging/
│   │   │   ├── Animation/
│   │   │   └── Rendering/
│   │   ├── Procedural-Graphics/
│   │   ├── Asset-Pipeline/
│   │   ├── Evaluation/
│   │   └── Bevy-Integration/
│   ├── Character-Creation/
│   └── Bevy/
└── Assets/
    ├── References/
    ├── Textures/
    ├── Models/
    ├── Blend-Files/
    └── Production-Samples/
```

The directory sketch is a target organization, not an instruction to move or overwrite existing user data. Add directories incrementally and preserve existing source paths.

## What to ingest

1. Official documentation and text source code relevant to a specific Skill.
2. Small, reproducible examples with clear provenance and license.
3. Tests and fixtures that demonstrate expected behavior.
4. Failure reports and corrective procedures from CRAI's own jobs.
5. Version-specific compatibility notes for Blender and the target game engine.

Do not bulk-ingest unrelated repository history, generated binaries, model weights, videos or large production scenes into the text extractor.

## What must remain outside text ingestion

- .blend, .glb, .gltf binary payloads, FBX, textures, images and videos;
- ZIP archives and model weights;
- credentials, local machine configuration and user-private project data;
- paid or access-controlled training content without permission.

These assets may later be indexed through a dedicated asset metadata/preview pipeline. They are not text Knowledge merely because they are stored below the Knowledge root.

## Provenance record

Every external source should have a record with:

- `source_id`;
- canonical URL;
- retrieval timestamp;
- upstream commit or release;
- license identifier and license-file path;
- attribution requirements;
- SHA-256 of downloaded archive or snapshot;
- local destination;
- ingestion status and extractor version;
- notes on excluded submodules or binary content.

A source is not considered learned/indexed until CRAI's Scanner, Extractor, Chunker, Embedding and active-generation checks confirm it. Keep acquisition, extraction, indexing and runtime retrieval as separate statuses.
