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

By default, the script writes to CRAI_HOME\Knowledge\Sources\Bevy\0.20.1 (or USERPROFILE\CRAI\Knowledge\Sources\Bevy\0.20.1 when CRAI_HOME is unset). It fetches the upstream Git tree for the exact tag, rejects truncated tree responses, and downloads up to 100 official source files selected from Animation, glTF, 3D, Asset, and ECS examples; bevy_animation, bevy_asset, bevy_gltf, and bevy_scene source modules; repository README and Cargo feature documentation.

The generated CRAI_SOURCE_MANIFEST.json records the tag, resolved commit SHA, collection timestamp, and downloaded paths. The knowledge pipeline must be run separately after review. The script never triggers a full knowledge rebuild.

## Version discipline

A project-specific Bevy version must be read from its Cargo.toml/Cargo.lock. Do not answer version-sensitive API questions from this collection if the project's pinned version differs. Collect that exact version as a separate source directory and keep multiple Bevy versions isolated. Bevy releases frequently contain breaking API changes, so source files from different versions must not be merged into one unversioned knowledge corpus.
