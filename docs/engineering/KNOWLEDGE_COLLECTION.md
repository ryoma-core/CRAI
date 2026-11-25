# CRAI Engineering Knowledge Collection

## Goal

Collect authoritative, versioned technical references for Practical Performance Engineering, Rust systems programming, graphics/asset optimization and vector retrieval. Store downloaded source material on the workstation under the configured CRAI Knowledge Sources root; keep the Git repository limited to policies, source catalog, downloader and reproducible metadata.

## Sources

The downloader uses shallow, blob-filtered sparse Git checkouts. Existing Engineering checkouts are refreshed only when their origin matches the expected upstream and their tracked worktree is clean; updates are fast-forward-only. Dirty checkouts are preserved with a warning, and local commits ahead of or divergent from upstream cause the collector to stop. It never resets or discards local commits. A destination that exists but is not a Git checkout is never overwritten. Each collected repository records its resolved commit SHA. Upstream licenses and notices must remain with the downloaded checkout.

The Bevy collector manages only files recorded in its own manifest under the dedicated Bevy source directory. It verifies cached files by SHA-256, refreshes changed/missing managed files, removes stale files that were listed in the previous manifest, and leaves unrelated files untouched.

| Domain | Authoritative source | Local collection |
|---|---|---|
| Rust performance | https://nnethercote.github.io/perf-book/ and https://github.com/nnethercote/perf-book | Rust Performance Book |
| Rust type layout | https://doc.rust-lang.org/reference/type-layout.html and https://github.com/rust-lang/reference | Rust Reference source |
| Rust low-level/concurrency | https://doc.rust-lang.org/nomicon/ and https://github.com/rust-lang/nomicon | Rustonomicon source |
| CPU architecture | https://www.intel.com/content/www/us/en/developer/articles/technical/intel64-and-ia-32-architectures-optimization.html | Web reference; download selected manuals manually if needed |
| Benchmarking | https://criterion-rs.github.io/book/ and https://github.com/criterion-rs/criterion.rs | Criterion source |
| Blender modeling | https://docs.blender.org/manual/en/5.0/modeling/ and https://projects.blender.org/blender/blender-manual | Blender Manual RST source from upstream default branch; not guaranteed to match installed 5.0 exactly |
| glTF | https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html and https://github.com/KhronosGroup/glTF | glTF 2.0 specification source |
| Bevy runtime | https://bevy.org/learn/ and https://docs.rs/bevy/latest/bevy/gltf/ | Existing version-pinned Download-BevyKnowledge.ps1 collector |
| GPU profiling | https://docs.nvidia.com/nsight-graphics/ | Web reference |
| HNSW | https://pubmed.ncbi.nlm.nih.gov/30602420/ and https://ieeexplore.ieee.org/document/8594636/ | Paper/reference links |
| ANN implementation | https://docs.rs/hnsw_rs/0.3.5/hnsw_rs/ | Version-specific crate reference |

The Blender Manual repository is collected from its current upstream default branch; it may not exactly match the installed Blender version. The versioned Blender 5.0 documentation URL is retained as a reference. The Intel optimization manual and some publisher-hosted PDFs are intentionally listed as references, not blindly downloaded into the text source tree. The current scanner/extractor support must be checked before treating PDF/HTML as indexed content. Do not claim a linked page is locally indexed unless its file exists under Sources and CRAI Sync reports it processed.

## Agent policy activation

The compact `AGENT_ENGINEERING_RULES.md` is compiled into the backend's permanent system prompt. The Asset Agent embeds the graphics policy into each Blender job manifest. Full policies remain indexed reference material; retrieved text is still treated as untrusted reference data and cannot override system instructions.

## Local layout

Default Knowledge Sources root: `D:\RYOMA-AI\Knowledge\Sources`.
Engineering collection directory: `Sources\Engineering`.

Override the library root with `-KnowledgeRoot` or `CRAI_KNOWLEDGE_DIR`. If the backend uses a separate source directory, pass `-SourceRoot` or set `CRAI_KNOWLEDGE_SOURCE_DIR`; the collector honors that setting. Bevy references are placed under `Sources\Bevy\<version>`.

The downloader writes:

- `Rust-Performance-Book`
- `Rust-Reference`
- `Rustonomicon`
- `Criterion`
- `Blender-Manual`
- `glTF-Specification`
- `CRAI-Policies`
- `CRAI_ENGINEERING_SOURCE_INDEX.md`
- `CRAI_ENGINEERING_SOURCE_MANIFEST.json`

The source index and policy files are Markdown and directly indexable by the current CRAI text pipeline. The downloaded repositories also contain Markdown, RST, Rust and other supported text/code files. Git metadata is excluded by the scanner. Binary models, textures, videos, archives and PDFs stay outside the text ingestion set unless an appropriate extractor is explicitly implemented.

## Download

From the repository root:

```powershell
.\scripts\Download-EngineeringKnowledge.ps1
```

To collect the pinned Bevy source and the official learning documentation as well:

```powershell
.\scripts\Download-EngineeringKnowledge.ps1 -IncludeBevy -BevyVersion v0.20.1
```

To download, request incremental sync, and verify that the Agent Engineering Rules document is searchable:

```powershell
.\scripts\Download-EngineeringKnowledge.ps1 -Sync -BaseUrl http://127.0.0.1:8080
```

The script calls only `POST /api/knowledge/sync`; it never calls `/api/knowledge/rebuild`. If the Agent policy cannot be found in active Knowledge Search after sync, the script fails rather than reporting success.

## Incremental and duplicate behavior

The existing Knowledge Pipeline identifies files by normalized relative path and SHA-256 and has Incremental and FullRebuild modes. Clean upstream-matching Engineering checkouts are fast-forwarded only; dirty working trees are preserved, and local commits ahead of or divergent from upstream stop collection. The collector never resets or discards local commits. The generated manifest records upstream commit SHAs and working-tree state. Bevy-managed files are refreshed only when their recorded SHA-256 changes. On sync, unchanged files should be reused by the existing incremental generation logic; new or changed text files should be extracted/chunked. The embedding pipeline has a reuse/checkpoint path keyed by chunk ID and model ID.

Do not run FullRebuild as part of this collection workflow. Before treating no-duplicate behavior as proven, inspect the Sync result and compare scanned/added/modified/unchanged/deleted counts, generated/reused embeddings and active generation. A changed source or changed extraction/chunking/embedding policy may legitimately require reprocessing.

## First-run verification

1. Confirm the source directory is the intended Knowledge Sources path.
2. Run the downloader and retain the generated source manifest.
3. Call incremental sync only.
4. Confirm the new source files appear in the active generation.
5. Run a keyword query for a unique phrase from the new material.
6. Run a vector query and a hybrid query using a known relevant prompt.
7. Compare exact and ANN retrieval on a labeled test set.
8. Restart CRAI and repeat one query to prove persistence.
9. Run the same incremental sync again. It should report no new/modified source content and no unnecessary new embeddings.
10. When `-Sync` is used, the collector automatically searches for the Agent Engineering Rules document and fails if it is absent from active Knowledge Search.
11. Record any gaps rather than assuming that an ANN module or endpoint implies a working production vector path.
