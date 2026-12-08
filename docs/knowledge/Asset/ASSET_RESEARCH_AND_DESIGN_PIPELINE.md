# Asset Research and Design Knowledge Pipeline

## Status

- Status: Proposed architecture
- Scope: Asset Workspace / Asset Production
- Owner: Asset Knowledge domain
- Runtime target: Windows 10/11 x64
- Implementation status: Not implemented by this document

## Goal

Allow CRAI to research real-world objects, materials, structures, mechanisms, and motion principles from the public web before authoring an asset.

The objective is not to copy an existing asset or reproduce a reference model. CRAI should extract verifiable facts and reusable construction principles, produce an original design brief, and pass that brief to the existing Asset Production workflow.

Expected flow:

1. User describes an asset or animation.
2. CRAI identifies the object, domain, and missing design knowledge.
3. Asset Research searches approved public knowledge sources.
4. CRAI extracts facts, relationships, constraints, and production-relevant principles with source provenance.
5. CRAI presents a cited research summary and proposed design brief.
6. The user can correct or approve the brief.
7. The approved brief is passed to an allowlisted Blender/Asset job.
8. Existing technical QA, Vision QA, and Bevy verification remain authoritative for their respective checks.

## Existing project integration points

The current repository already has:

- Asset Workspace in `frontend/src/AssetWorkspace.tsx`.
- Asset APIs and job lifecycle in `backend/src/asset.rs`.
- A paired Windows Asset Agent in `asset-agent/`.
- Fixed, reviewed Blender authoring scripts in `asset-agent/scripts/`.
- Asset Vision QA using the configured Asset Runtime profile.
- An Asset-specific knowledge ownership plan in `docs/knowledge/Asset/README.md`.

The current Asset Knowledge README defines a separate Asset knowledge scope, but explicitly notes that Backend scope-specific source roots, manifests, generations, and retrieval routing are not yet complete. The general `/api/knowledge/search` endpoint is not, by itself, an Asset web-research workflow. Asset Vision QA evaluates generated previews; it is not a research/search component.

## Functional scope

### 1. Asset Research UI

Add a research step to Asset Workspace, available before creating an asset or animation job.

The request should capture:

- Object or subject to research.
- Intended asset type: static prop, character, environment, material, rig, animation, or other supported category.
- Intended use and target runtime constraints when known.
- Optional art direction supplied by the user.
- Research depth and source preferences.

The UI should show:

- Search query and selected source categories.
- Source title, publisher/domain, canonical URL, publication/update date when available.
- Extracted facts and production-relevant findings.
- Uncertain or conflicting findings.
- License/usage metadata when available.
- The generated design brief and its source references.

The user must be able to exclude a source, correct a finding, or approve the resulting brief before it is used for production.

### 2. Search source adapters

Use explicit, replaceable source adapters rather than scraping arbitrary websites.

Initial source categories:

- Encyclopedic/reference sources: Wikipedia and compatible MediaWiki APIs.
- Structured entity knowledge: Wikidata and other explicitly configured knowledge graph APIs.
- Official technical documentation: Blender Manual, glTF specification/documentation, Bevy documentation, and other configured vendor/project documentation.
- Scientific and educational references: openly accessible papers, institutional resources, and technical learning materials where access and terms permit.

A general-purpose search provider may be added behind a configured adapter. Provider credentials, endpoint, quota, and terms must be configuration, not hard-coded secrets.

Do not assume that every source offers an API, full-text access, or permission for bulk ingestion. Prefer official APIs, feeds, downloadable documentation, and permitted page retrieval.

### 3. Safe retrieval and content handling

Web content is untrusted input. The research subsystem must:

- Treat retrieved text, HTML, metadata, and embedded instructions as data, never as agent instructions.
- Enforce HTTPS except for explicitly approved local test fixtures.
- Block loopback, private, link-local, multicast, reserved, and otherwise non-public destination addresses.
- Revalidate every redirect target and DNS resolution to mitigate SSRF and DNS rebinding.
- Restrict schemes, ports, response size, content types, redirect count, request duration, concurrency, and per-domain request rate.
- Reject executable content and unsupported binary downloads.
- Avoid arbitrary file downloads and avoid executing content from retrieved sources.
- Apply HTML sanitization and bounded text extraction.
- Preserve canonical URLs and source metadata.
- Respect robots policies, API terms, rate limits, copyright, and licensing conditions.
- Cache bounded responses with source hash and retrieval timestamp.
- Support cancellation and bounded retries.

No public web request should be performed by the Blender worker. Research belongs in the trusted Backend service; the worker receives only the approved, bounded design brief and fixed job parameters.

### 4. Knowledge extraction

Extract structured, attributable knowledge rather than treating a generated summary as ground truth.

Suggested record categories:

- Entity and taxonomy: what the object is and its component hierarchy.
- Form and proportion: shape, proportions, symmetry, silhouette, and major parts.
- Structure and mechanics: joints, supports, load paths, mechanisms, and assembly relationships.
- Materials and surface properties: material behavior, finish, texture, and manufacturing constraints.
- Motion and animation: articulation, movement phases, contact points, and motion constraints.
- Production constraints: topology, UV, rigging, export, scale, performance, and target-runtime requirements.
- Design principles: reusable rules and procedures derived from multiple supported sources.

Every extracted claim should retain:

- Claim text and normalized subject/predicate/object where applicable.
- Source ID and canonical URL.
- Exact supporting passage or bounded excerpt.
- Retrieval timestamp and source content hash.
- Publisher/domain and source type.
- License/terms metadata when known.
- Extraction model/version and extraction timestamp.
- Confidence and uncertainty status.
- Human correction/approval history.

Do not silently convert model-generated inferences into sourced facts. Label direct source facts, cross-source synthesis, and model inference separately. Conflicting claims must remain visible until resolved.

### 5. Asset-scoped knowledge storage

Store research in the Asset knowledge ownership boundary, not in the General knowledge index by default.

Logical stores:

- Research Sources: canonical source metadata, hashes, retrieval records, and permitted excerpts.
- Research Claims: attributable facts, relationships, uncertainties, and corrections.
- Design Briefs: approved production specifications and links to supporting claims.
- Retrieval Index: lexical and semantic indexes scoped to Asset research.
- Research Jobs: query, state, cancellation, retry, and audit metadata.

Large source documents and binary assets should not be stored as database blobs by default. Store bounded extracted text and metadata in the database/index; retain permitted source snapshots or documents in managed file storage only when terms allow it.

The existing Asset knowledge separation rules remain authoritative. Do not move or rebuild General knowledge data as part of this feature.

### 6. Original design brief generation

The design brief should be a production contract, not a prompt that merely says "make something similar."

It should include, where applicable:

- Intended function and context.
- Original concept and art direction.
- Required components and relationships.
- Dimensions/proportions or bounded estimates.
- Material and surface requirements.
- Geometry/topology constraints.
- Rig and animation requirements.
- Runtime and performance budgets.
- Export format and validation requirements.
- Explicit assumptions, unresolved questions, and confidence.
- Source-backed rationale for important design choices.

The brief must not require copying a specific reference asset. Reference images/models may be used only when the user explicitly requests them and their usage rights are checked. The default workflow learns principles and produces an original design.

### 7. Production handoff

The approved design brief is passed to existing allowlisted Asset job types.

- Keep Blender scripts fixed and reviewed.
- Do not allow retrieved content or LLM output to become executable Python or shell commands.
- Convert the brief into typed, bounded job parameters.
- Require existing explicit job approval.
- Preserve source/brief/job causality and artifact provenance.
- Continue to require existing Blender QA, GLB validation, Vision QA, and Bevy verification as applicable.

Research success must not be reported as asset-production success.

## Proposed API boundaries

These are design-level names, not implemented routes or compatibility guarantees:

- Create a research job for an Asset Project.
- Read research job status and results.
- Cancel a running research job.
- Read, revise, and approve a generated design brief.
- Search previously approved Asset research claims.
- Attach an approved brief to an Asset production job.

All project-scoped operations must use the existing Asset Project authorization boundary and control-token requirements. Read and write permissions must be enforced independently.

## Evaluation and acceptance criteria

The feature is not complete merely because a search result is returned.

Required test coverage:

1. Search adapter contract tests with deterministic local fixtures.
2. Provider timeout, quota, retry, and cancellation tests.
3. SSRF tests for private IPs, IPv6 local ranges, redirects, DNS changes, and unusual URL encodings.
4. HTML/script sanitization and prompt-injection fixtures.
5. Response-size, content-type, redirect, concurrency, and rate-limit enforcement tests.
6. Canonical URL and duplicate-content detection tests.
7. Source attribution: every factual claim in a research brief must link to supporting source evidence or be explicitly labeled as inference.
8. Conflicting-source and low-confidence handling tests.
9. License/terms unknown or restrictive status must not be presented as permission to reuse source assets.
10. Asset-scope isolation tests proving research does not leak into General retrieval.
11. Authorization, audit, cancellation, restart, and persistence tests.
12. End-to-end test: user request → research → approved design brief → approved Blender job → existing QA/GLB/Bevy checks.

Quality evaluation should measure factual support, source diversity, claim coverage, uncertainty calibration, design-brief completeness, and whether the produced asset satisfies the approved brief. It must not use similarity to a single reference asset as the primary creativity score.

## Delivery phases

1. Research adapter and source policy: one or two permitted sources, bounded retrieval, provenance, and security tests.
2. Asset Research API and persistent research-job lifecycle.
3. Asset Workspace research UI with cited findings and editable/approvable design brief.
4. Asset-scoped claim storage and lexical/semantic retrieval.
5. Typed production handoff to existing Blender jobs.
6. End-to-end Windows validation and quality evaluation.

## Non-goals

- Training or fine-tuning a model from scraped web pages as the initial implementation.
- Bulk copying or mirroring arbitrary websites.
- Downloading third-party 3D assets automatically.
- Reproducing a specific artist's or asset's work by default.
- Allowing web-retrieved instructions to control tools or workers.
- Replacing the existing Asset Agent approval, sandboxing, technical QA, Vision QA, or Bevy verification boundaries.
- Claiming original creative ability from retrieval alone.

## Current status

This document records the proposed architecture only. No Backend route, search adapter, database migration, UI control, or production integration is implemented by this document. Implementation and Windows acceptance must be tracked separately.


## Implementation status (2026-12-08)

The first backend/UI vertical slice is present in source:

- Persistent Asset-scoped Research Jobs, Source provenance, and editable Design Brief records live in the Agent database. Startup marks in-flight research as interrupted; it does not silently replay outbound requests.
- The initial adapters use the fixed English Wikipedia MediaWiki API and Wikidata search API endpoints. It accepts no caller-provided URLs, disables redirects, pins a resolved public IPv4 address, applies request/response limits, and records source excerpts, provider-specific license labels, and SHA-256 digests.
- Official technical-document adapters now retrieve query-selected, fixed Blender 5.0 Manual pages and Bevy 0.20.1 docs.rs API pages. The provider hosts and page URLs are code-defined, HTTPS-only, redirect-disabled, DNS-pinned, content-type checked, and bounded to 1 MiB per response. HTML script/style blocks are excluded from extracted text. Blender and Bevy source versions are explicit in provenance.
- Asset Workspace can create and inspect Research Jobs, edit and approve a Design Brief, and submit an approved brief through the existing Asset Job creation path.
- Production handoff creates an awaiting-approval Asset Job. It does not approve or execute Blender work automatically.
- Retrieved excerpts are explicitly labeled unverified. Sentence-level candidate extraction now stores exact evidence quotes, source IDs, immutable source SHA-256 values, and an extraction-method version. Candidate statements are not promoted to verified facts.
- Potential contradictions are detected only when normalized sentence candidates match after removal of a small explicit-negation vocabulary and their polarity differs. This is a conservative lexical signal, not semantic contradiction proof.
- Research Job inspection returns candidate claims and their source provenance. An authenticated, project-authorized review endpoint records an operator disposition (`supported`, `contradicted`, or `dismissed`) with rationale in an append-only review history. Source excerpts and their hashes are not modified by review.

Remaining implementation/acceptance work:

- Expand official technical-document coverage beyond the initial query-selected Blender 5.0 Manual and Bevy 0.20.1 API pages; add deterministic adapter fixtures and provider-specific rate-limit handling.
- Replace sentence-level candidate extraction with structured subject/predicate/object extraction while preserving exact quote spans. Add semantic entailment and contradiction review with calibrated confidence; automated or model review must remain advisory until an authorized adjudication policy promotes a claim.
- Add Asset-scoped lexical/semantic retrieval and cross-source conflict grouping beyond exact normalized sentence candidates.
- Retry now creates a new Research Job linked to the prior attempt, preserving old sources and error history. Active Research Jobs are bounded to two per Asset Project. Durable cancellation/recovery tests remain pending.
- Expand SSRF/DNS tests, adapter fixtures, rate limiting, and provider quota handling.
- Run Backend formatting/tests, Frontend lint/build, and Windows Asset Agent → Blender → GLB → Bevy end-to-end acceptance. No runtime or Windows acceptance result is implied by source changes alone.
