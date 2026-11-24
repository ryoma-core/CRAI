# Bevy Knowledge Collection

## Version baseline

The collector defaults to Bevy 0.20.1 (v0.20.1), released on 2026-10-28. Upstream release: https://github.com/bevyengine/bevy/releases/tag/v0.20.1.

Official references:
- https://bevy.org/news/bevy-0-20/
- https://bevy.org/learn/migration-guides/0-19-to-0-20/
- https://docs.rs/bevy/0.20.1/bevy/
- https://github.com/bevyengine/bevy/tree/v0.20.1/examples

## Collection

Run from PowerShell:

    .\scripts\Download-BevyKnowledge.ps1

By default, the script writes to CRAI_HOME\Knowledge\Sources\Bevy\0.20.1 (or USERPROFILE\CRAI\Knowledge\Sources\Bevy\0.20.1 when CRAI_HOME is unset). It fetches the upstream Bevy Git tree for the exact tag and the official bevy-website Git tree at a recorded commit. It rejects truncated tree responses and downloads selected official sources from:
- Animation, glTF, 3D, Asset, and ECS engine examples
- bevy_animation, bevy_asset, bevy_gltf, and bevy_scene source modules
- Repository README and Cargo feature documentation
- Official Quick Start and Book pages
- The version-matched 0.19-to-0.20 migration guide
- Official learning-code examples for animation, glTF, assets, 3D, and scenes

Bevy engine sources are stored under the version directory. Website material is stored under website/<website-commit>/ so refreshed website snapshots cannot silently overwrite older documentation. CRAI_SOURCE_MANIFEST.json records both commit SHAs, collection timestamp, file counts, and downloaded paths. The knowledge pipeline can be run separately after review, or requested explicitly with the collector's `-Sync` switch. That switch calls CRAI's incremental `POST /api/knowledge/sync` endpoint after the manifest is written; it does not trigger a full knowledge rebuild. Example:

    .\scripts\Download-BevyKnowledge.ps1 -Version v0.20.1 -Sync -BaseUrl http://127.0.0.1:8080

The CRAI backend must already be running and its configured Knowledge Sources root must resolve to the same `CRAI_HOME\Knowledge\Sources` location. Review the manifest and source version before syncing.

## Version discipline

A project-specific Bevy version must be read from its Cargo.toml/Cargo.lock. Do not answer version-sensitive API questions from this collection if the project's pinned version differs. Collect that exact version as a separate source directory and keep multiple Bevy versions isolated. Bevy releases frequently contain breaking API changes, so source files from different versions must not be merged into one unversioned knowledge corpus.
