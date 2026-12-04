# Bevy Knowledge Collection

## Version baseline

The local inventory supplied on 2026-12-04 confirms the version-pinned Bevy 0.20.1 collection at:

\`\`\`text
D:\RYOMA-AI\Knowledge\Sources\Bevy\0.20.1
\`\`\`

The collection includes \`CRAI_SOURCE_MANIFEST.json\`, engine source files, examples, documentation and website material. A separate \`Sources\Bevy\bevy\` checkout is also present in the inventory, but the version-pinned \`0.20.1\` directory is the canonical source for TEA_TIME compatibility work.

Official references:
- https://bevy.org/news/bevy-0-20/
- https://bevy.org/learn/migration-guides/0-19-to-0-20/
- https://docs.rs/bevy/0.20.1/bevy/
- https://github.com/bevyengine/bevy/tree/v0.20.1/examples

## Collection status and operating rule

The one-time downloader \`scripts/Download-BevyKnowledge.ps1\` has been removed because its output and manifest are already present in the supplied local inventory. Do not recreate the same collection under another directory or download it again.

The existing source tree is preserved. This inventory confirms local file presence only; it does not prove that CRAI has completed extraction, chunking, embedding or active-generation publication.

Run the separate incremental Knowledge Sync only when the local source tree is ready:

\`\`\`powershell
.\scripts\Sync-CRAIKnowledge.ps1
\`\`\`

The Sync script does not download, clone, refresh or delete Bevy sources and does not invoke FullRebuild.

## Version discipline

A project-specific Bevy version must be read from its Cargo.toml/Cargo.lock. Do not answer version-sensitive API questions from this collection if the project's pinned version differs. Keep multiple Bevy versions isolated. Bevy releases frequently contain breaking API changes, so source files from different versions must not be merged into one unversioned knowledge corpus.
