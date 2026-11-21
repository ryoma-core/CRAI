# CRAI Graphics Harness

## Status and scope

This document defines a CRAI-native graphics agent harness. It adapts publicly documented agent-harness principles; it does not reproduce proprietary GPU Harness or Higgsfield internals.

The existing CRAI Asset Generation Engine remains the execution foundation. This layer adds reusable graphics knowledge, skill selection, visual context, adaptive orchestration, evaluation, and experience capture.

Keep the existing Phase 0-18 roadmap. Integrate this capability into the existing Knowledge, Cognitive Core, Agent Execution, Asset Generation, Workspace, and Evaluation workstreams. Do not create or renumber roadmap phases.

## Existing implementation to reuse

- `backend/src/asset.rs`: Asset Project, agent pairing, job approval, job lifecycle, artifact storage.
- `asset-agent/src/main.rs`: Windows worker, Blender discovery, fixed job dispatch, isolated job folders, artifact upload.
- `asset-agent/scripts/create_static_prop.py`: deterministic static-prop generation.
- `asset-agent/scripts/create_humanoid_character.py`: MPFB2 humanoid generation.
- `docs/ASSET_GENERATION_ENGINE.md`: asset production pipeline, security boundary, provider abstraction, QA and Bevy export.
- `docs/ASSET_KNOWLEDGE_SOURCES.md`: Blender, MPFB2, Bevy and asset knowledge ingestion boundaries.
- Existing Knowledge Pipeline: source scan, extraction, chunking, embedding, generation activation and retrieval.
- Existing Cognitive Core, project memory, workspace planning, execution permission and evaluation modules.

Do not create parallel asset job, project, permission, or memory stores.

## Harness responsibilities

### 1. Goal and brief normalization

Convert a natural-language request into a bounded Graphics Brief:

- target asset or scene;
- art direction and visual references;
- target application and exact version;
- dimensions, scale and coordinate convention;
- polygon, material, texture and memory budgets;
- output formats;
- project-specific naming and folder conventions;
- acceptance criteria and prohibited changes.

Missing critical constraints must be surfaced before execution. Defaults must be explicit and recorded in the job manifest.

### 2. Visual context registry

Maintain references to visual artifacts without placing every image in the LLM prompt:

- stable asset/reference ID;
- project and job association;
- artifact URI or managed storage reference;
- content hash;
- dimensions, media type and color space when known;
- semantic tags and short human-authored description;
- source, license and attribution;
- relationships such as character identity, room variant, material family or camera view.

The registry stores metadata and references. Binary images, videos, textures and .blend files remain in asset storage, not the text-only Knowledge extractor.

### 3. Graphics Skill registry

A Skill is a versioned, bounded procedure, not merely a retrieved paragraph. Each Skill declares:

- ID, version, domain and task intent;
- required inputs and preconditions;
- supported Blender/application versions;
- required tools and optional providers;
- execution steps and output contract;
- safety classification and approval requirements;
- validation rules and known failure modes;
- provenance, license and source references;
- evaluation fixtures and success criteria.

Skills should be small and composable. A scene-building plan may combine blockout, material authoring, lighting, camera setup and export-validation Skills.

### 4. Adaptive orchestration

Build a task graph from the brief and selected Skills. Do not hard-code one universal A-to-Z workflow.

The orchestrator should:

1. inspect project constraints and current scene state;
2. retrieve relevant knowledge and candidate Skills;
3. resolve dependencies and provider capabilities;
4. produce a reviewable plan with expected artifacts;
5. request approval for operations that execute scripts, modify project files, use paid providers or access external resources;
6. dispatch bounded jobs to the existing Asset Agent or another registered provider;
7. collect structured results and evidence;
8. recover from retryable failures without overwriting approved outputs.

A plan is not execution. Existing permission and audit mechanisms remain authoritative.

### 5. Execution adapters

Initial adapter: existing Windows Asset Agent + Blender Python.

Future adapters may include MCP-compatible DCC tools, image-generation providers, image-to-3D providers, mesh processing, rigging and motion providers. Every adapter must declare capabilities, versions, license constraints, input/output formats, cost characteristics and trust boundary.

Do not treat MCP as a security boundary. A tool adapter must enforce the same path, approval, timeout, resource and audit controls as other execution routes.

### 6. Visual perception

The current text-generation model must not be assumed to understand image pixels. Visual inspection requires an explicit Vision-capable provider or a deterministic image/scene analysis path.

Use a provider interface so the system can operate in degraded mode when no Vision provider is configured. In degraded mode, report structural checks only and request human visual review; never claim visual quality was verified.

Visual context should be selectively retrieved by asset/reference ID and task relevance rather than loading the entire image history into the reasoning prompt.

### 7. Evaluation and feedback loop

Separate structural checks from visual judgments.

Structural checks may include object counts, dimensions, transforms, mesh statistics, UV layer presence, material slots, texture references, camera/light presence, export existence, file size, and re-import results.

Visual evaluation may assess silhouette, composition, style consistency, readability, lighting, material appearance and reference similarity. Record the evaluator/provider and confidence. Human approval remains available for subjective or high-impact decisions.

A failed evaluation creates a bounded correction task. The system must preserve the failed artifact and logs, create a new revision, and compare it against the previous result.

### 8. Experience Memory

Capture reusable, evidence-backed experience:

- brief and normalized constraints;
- selected Skills and versions;
- plan and execution parameters;
- Blender/application/provider versions;
- input and output hashes;
- logs, exit codes and elapsed time;
- structural and visual evaluation results;
- user review decisions;
- failure category and corrective action;
- whether the correction improved the measured result.

Only promote a procedure into a reusable Skill after it passes its evaluation fixtures and provenance checks. Do not convert a single successful run or an unverified model assertion into a general rule.

## End-to-end control loop

1. Understand: normalize the goal and constraints.
2. Observe: inspect project, scene, references and existing assets.
3. Retrieve: find relevant knowledge, Skills and prior experiences.
4. Plan: create a dependency-aware task graph and acceptance criteria.
5. Approve: obtain required user authorization.
6. Execute: run bounded operations through registered adapters.
7. Observe: collect scene metadata, logs, renders and artifacts.
8. Evaluate: run structural checks and available visual review.
9. Correct: create a new revision for failed criteria.
10. Learn: record evidence and promote validated procedures.

## Trust and safety invariants

- Model output is untrusted input, including generated Python.
- Never execute arbitrary model-authored scripts in the Axum request process.
- Use the existing approval and audit path.
- Keep worker execution separate from the backend.
- Restrict filesystem access to registered project/job directories.
- Enforce timeouts and bounded output sizes.
- Do not silently overwrite approved assets.
- Preserve source/license/attribution metadata for references, code, models and generated assets.
- Do not download paid or access-controlled training material without authorization.
- Do not index binary assets as text or claim they were learned by the current text extractor.

## Delivery sequence

1. Establish the Skill and source manifests and add evaluation fixtures.
2. Add deterministic Blender scene inspection and structured metadata output.
3. Add a versioned Skill resolver and task-plan representation using existing project/task infrastructure.
4. Extend the Asset Agent through explicit allowlisted job types and approval-gated dispatch.
5. Add Vision provider abstraction and visual review records.
6. Add iterative correction and Experience Memory promotion.
7. Add Bevy-specific import and runtime validation using the game's pinned version.

Each slice must include tests and must not be described as complete until runtime evidence exists.
