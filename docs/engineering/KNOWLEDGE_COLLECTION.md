# CRAI Engineering Knowledge Collection

## Existing local collection

The supplied 2026-12-04 file inventory confirms these Engineering sources and generated metadata already exist under \`D:\RYOMA-AI\Knowledge\Sources\Engineering\`:

- Rust Performance Book
- Rust Reference
- Rustonomicon
- Criterion
- Blender Manual
- glTF Specification
- \`CRAI-Policies\`
- \`CRAI_ENGINEERING_SOURCE_INDEX.md\`
- \`CRAI_ENGINEERING_SOURCE_MANIFEST.json\`

The Bevy v0.20.1 source/docs collection and its \`CRAI_SOURCE_MANIFEST.json\` also already exist under \`Sources\Bevy\0.20.1\`.

These are treated as collected inputs, not as proof that every file has completed extraction, chunking, embedding or active-generation publication.

## Operating workflow

The one-time Engineering and Bevy downloaders have been removed from the repository after their outputs were confirmed in the local inventory. Do not recreate duplicate checkouts under alternate paths.

For any future missing source group, use its dedicated collector only after checking the local inventory. Run Sync separately:

\`\`\`powershell
.\scripts\Sync-CRAIKnowledge.ps1
\`\`\`

The Sync script operates on the existing \`Sources\` tree only. It performs Embedding preflight, calls \`POST /api/knowledge/sync\`, and checks that the Agent Engineering Rules document remains searchable. It does not download, clone, update or delete source repositories and never invokes FullRebuild.

## Incremental and duplicate behavior

The Knowledge Pipeline identifies files by normalized relative path and SHA-256. Same path plus same hash should be unchanged/reused; same path plus changed hash should be modified/reprocessed. A new path is a new document even if another path has identical contents. This is not global cross-path content deduplication.

The embedding reuse/checkpoint path is keyed by chunk ID and model ID. Before treating no-duplicate behavior as proven, inspect Sync counters for scanned/added/modified/unchanged/deleted documents, generated/reused embeddings and active generation.

## Safety

- Preserve the existing Knowledge Generations, Checkpoints and legacy index.
- Do not use FullRebuild for routine collection updates.
- Do not delete or relocate local source directories as part of repository cleanup.
- Preserve upstream licenses and notices.
- Verify extraction, chunking, embedding and retrieval separately from source-file presence.
