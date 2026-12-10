# CRAI Asset Generation Engine

## Objective

Add a production-oriented, user-supervised asset creation capability to CRAI. The goal is not merely to generate pictures or primitive meshes. The target is polished, game-usable 3D assets, especially stylized humanoid characters with usable topology, UVs, materials, skeletons, skin weights, and animation clips.

This document is the architecture baseline and tracks the partial implementation status below. Initial specialist provider adapters now exist for Text-to-Image and experimental Image-to-3D; the full production character workflow and end-to-end material QA remain partial.

## Implementation status (2026-11-23)

The first executable control-plane and local-worker slice is now present in the repository:

- Backend SQLite schema and API: Asset Project creation/listing, one-time pairing codes, agent enrollment/heartbeat/revocation, local-directory selection commands, approval-gated jobs, and job result reporting.
- Frontend: Asset Studio view for Asset Project creation, Agent pairing, directory registration requests, static-prop/MPFB-humanoid job creation, approval, and status display.
- Windows agent: Rust console process, outbound HTTPS polling, native folder picker, local-only canonical directory storage, Blender discovery, fixed embedded scripts, per-job output folders, 15-minute process timeout, and bounded log-tail reporting.
- Static prop worker: fixed Blender script for crate/pillar/orb generation, preview PNG rendering, and .blend/.glb export.
- MPFB humanoid worker: requires Blender 4.2+ with MPFB2 enabled; creates an MPFB base human, applies a bounded phenotype selection, adds MPFB's game_engine standard rig, optionally attaches user-selected MPFB .mhclo clothing and hair assets from the installed local asset library, authors initial Idle/Walk/Run NLA clips, runs structural scene QA, renders a preview PNG, and exports .blend/.glb.
- Humanoid animation QA requires non-empty keyed CRAI_Idle, CRAI_Walk, and CRAI_Run Actions; the Blender worker assigns each Action as active while inserting keyframes before creating its NLA strip.
- Image-to-3D providers are optional Windows-side integrations only. The currently documented Stable Fast 3D adapter is experimental and must pass local Python/PyTorch/CUDA compatibility checks before use.
- Bevy reload-check worker: creates a temporary example and temporary GLB copy, then runs the project's locked Cargo example to load the GLB through Bevy AssetServer and wait for recursive dependencies. This is a separate job and requires explicit approval because it executes project code.
- Cargo execution jobs: support cargo build --locked --workspace, cargo test --locked --workspace, and validated cargo run --locked --bin <name> -- <args>. They require a pre-existing Cargo.lock, pass arguments without a shell, have timeout/cancellation handling, and require explicit approval.
- General development Toolchain Jobs: support npm run build, npm run lint, npm test, and python -m pytest -q -p no:cacheprovider (without pytest's cache provider). npm jobs require an existing package-lock.json or npm-shrinkwrap.json; CRAI does not install or update dependencies. All jobs use a fixed command allowlist, a per-job approval gate, a 15-minute timeout, cancellation polling, process-tree termination, bounded log tails, and a JSON report artifact.
- Artifact path: the Agent uploads the GLB, preview PNG, and quality-report.json to backend storage; Asset Studio displays the preview and provides GLB and QA report downloads. Storage defaults to ./data/assets and should be moved to a persistent volume with CRAI_ASSET_STORAGE.
- Knowledge sources and a PowerShell downloader are listed in docs/ASSET_KNOWLEDGE_SOURCES.md and scripts/Download-AssetKnowledge.ps1.

****Implemented Asset Studio workflow:** Asset Projects now keep a durable, project-scoped conversation timeline. User production briefs are stored as user turns linked to their Asset Job; Agent completion/failure and promotion outcomes are stored as assistant turns linked to the same job. Animation revisions and QA rework jobs persist parent-job lineage and revision numbers, and the job list exposes the parent relationship. Asset Jobs have a bounded priority value (0–100); the Windows Agent claims queued work by descending priority with FIFO tie-breaking, using an atomic SQLite UPDATE/RETURNING claim.

**Implemented Asset Promotion workflow:** A linked Game Project can be registered separately through the paired Windows Agent's native folder picker. The canonical filesystem path remains local to the Agent; the backend stores only the Game Project ID, Agent ID, and display label. After a successful Asset Job, the user can explicitly request promotion. The Agent downloads the stored GLB, validates the GLB container, verifies SHA-256, and publishes it under `Assets/CRAI/<job_id>/asset.glb`. Promotion refuses to overwrite existing files, uses a same-directory staging file and create-if-absent hard link, and is idempotent when a retry finds the exact same hash. Promotion state and errors are visible in the job history and conversation timeline.

**Implemented after the initial status above:** approval-gated Blender Interactive Review launches the source .blend in the paired Windows Agent's interactive desktop session. Windows backend Toolchain Jobs support optional Job Object CPU hard caps and job-memory ceilings via CRAI_TOOLCHAIN_CPU_LIMIT_PERCENT and CRAI_TOOLCHAIN_MEMORY_LIMIT_MIB. Asset Agent Cargo, Bevy, and Blender worker processes also use Job Objects with default ceilings of 85% CPU and 75% of detected physical RAM. CRAI_ASSET_CPU_LIMIT_PERCENT and CRAI_ASSET_MEMORY_LIMIT_MIB override these defaults (0 disables the corresponding ceiling); Job Object attachment fails closed. Interactive Blender Review preserves its Job Object resource limits after the Agent releases its handle.

**Additional process isolation baseline (2026-12-01):** Windows Asset Agent workers are created suspended and assigned to a Windows Job Object before resume; CPU hard-cap and job-memory limits are configured fail-closed. These controls are resource/process restrictions, **not** a complete security sandbox: they do not yet provide filesystem/network isolation or Windows AppContainer/restricted-token isolation.
**Still not implemented:** an embedded browser 3D viewport with annotation tools, full low-privilege Windows sandboxing/AppContainer, Blender crash recovery, deformation/animation-quality QA, facial rig generation, automated Bevy re-import validation, and visual deformation QA. The humanoid worker authors initial generic Idle/Walk/Run NLA clips, but general motion generation/retargeting and animation quality validation remain future work. Arbitrary shell/package-manager commands are intentionally not supported; only the fixed Toolchain allowlist is available. Integration tests and interactive application supervision remain pending.

**Test status:** The 2026-11-25 Asset Studio feature commits explicitly use [skip ci]. No backend/frontend build, automated tests, or paired Windows Agent execution was run for these changes. The Windows Agent, Blender, MPFB runtime, Stable Fast 3D Windows adapter, animation export, structural QA, Bevy reload harness, and new Cargo/npm/Python Toolchain Jobs still require execution on the actual workstation. Bevy reload requires a root package with Bevy + bevy_gltf and an existing Cargo.lock; it runs cargo run --locked and never edits Cargo.lock. Home-PC validation is still required.

The current agent runs as the signed-in Windows user and loads that account's Blender extension preferences. Per-job folders and timeouts are implemented, but they do not constitute a security sandbox. The optional Job Object quotas described above apply to backend Toolchain Jobs only, not to Blender jobs launched by the Asset Agent.

**Asset Studio authorization hardening (2026-12-07):** all Asset Studio mutation endpoints require the configured `CRAI_CONTROL_TOKEN` via `x-crai-control-token`. When the Asset Project is linked to a Game Project, mutations also require that Game Project's project-scoped `workspace.write` grant. The frontend forwards the current session token from Intelligence Workspace > Security & Agent Control and displays a warning when it is absent. Job approval/cancellation, revision, priority changes, Agent revocation, and promotion/retry append audit and cross-system ledger events in the same transaction as the state change when a linked Game Project exists. Paired Agent callbacks continue to use their separate Agent credential. These changes have not yet been exercised against the Windows runtime. Use a dedicated Windows account for early tests and do not register a directory containing secrets or unrelated sensitive data. The credential file is encrypted with current-user Windows DPAPI and ACL-restricted by the Asset Agent when written. Existing plaintext credential files are migrated on the next successful load. DPAPI user-scope data cannot be moved to another Windows account or workstation; re-pair the agent if the original user profile is unavailable.

---

## Product boundary

Use CRAI's configured local Generation model as the reasoning and orchestration model (currently Qwen4-35B-A3B on the primary workstation). Do not force it to generate geometry or animation directly. Add specialist providers behind independent adapters:

- Image generation: concept art, reference views, turnarounds, and PBR texture-map images through the optional authenticated ComfyUI provider. Image outputs still require visual and material QA.
- Image-to-3D: initial shape and material generation.
- Mesh processing: retopology, decimation, UV, normals, and material cleanup. A first Blender Material Builder job now creates UVs, binds supplied PBR maps, packs images, and exports GLB; seam/tangent-space and perceptual QA remain future work.
- Rigging: skeleton generation, skin weights, IK/FK controls, optional facial rig.
- Motion: text-conditioned motion generation, motion retargeting, clip cleanup.
- DCC automation: Blender Python API for deterministic scene operations and export.

Provider choice must remain configurable. Candidate projects such as Hunyuan3D, UniRig, and HY-Motion require independent evaluation for license, commercial-use terms, model weights, GPU requirements, output quality, and compatibility before being selected.

## Pipeline

1. **Brief**: define art direction, character proportions, silhouette, dimensions, target platform, polygon/texture budgets, rig type, animation list, and acceptance criteria.
2. **Reference**: generate or approve front/side/back references and detail callouts. Preserve a stable character identity across views.
3. **Geometry**: generate a base mesh and material candidates. Treat the result as an intermediate, not a finished game asset.
4. **Mesh preparation**: use Blender to validate transforms, normals, topology, object origins, naming, UV islands, material slots, and texture packing. Retopologize where generated topology is unsuitable for deformation.
5. **Rigging**: create or map a humanoid skeleton, bind skin weights, and validate deformation at representative poses. Support a consistent project skeleton to simplify retargeting.
6. **Animation**: generate or retarget named clips (initial target: Idle, Walk, Run, Jump, Interact). Define root-motion and in-place policies explicitly.
7. **QA**: inspect topology, UVs, texture dimensions, material references, bounds, skeleton hierarchy, skin weights, animation ranges, and export size. Include visual approval because automated checks cannot judge all art-quality defects.
8. **Export**: produce GLB/glTF with embedded or correctly referenced PBR textures and animation clips.
9. **Engine integration**: re-import in a clean scene, verify the asset with the project's pinned Bevy version, register the asset path and animation names, and attach provenance metadata.

## Blender worker design

Blender is the deterministic DCC and automation layer, not the generative model itself.

- Use a versioned Python script package with explicit inputs and outputs.
- Run Blender in a separate worker process, not inside the Axum request handler.
- Use per-job working directories and immutable input snapshots.
- Capture Blender version, script revision, stdout/stderr, exit code, elapsed time, and generated file hashes.
- Keep intermediate .blend files for review and reproducibility.
- Export GLB/glTF only after validation gates pass.
- Never let a model write arbitrary paths or silently overwrite an existing project asset.

## Security model

A Blender Python script can execute arbitrary Python code. It must be treated as untrusted executable content, even when generated by CRAI.

- Do not reuse the Compiler Feedback executor or broaden its fixed Cargo command allowlist.
- Do not run Blender inside the CRAI API process.
- Use a dedicated low-privilege worker identity and isolated per-job filesystem.
- Mount only the job input and output directories; deny access to secrets, user profiles, SSH keys, cloud credentials, and unrelated project data.
- Disable network access by default.
- Enforce time, memory, CPU, output-size, and process-count limits.
- Require explicit user approval before executing generated Blender scripts.
- Audit the requester, grant, script hash, Blender binary/version, inputs, outputs, and result.
- Treat external model weights and generated files as untrusted inputs and scan/validate them before project registration.

## Proposed CRAI components

| Component | Responsibility |
|---|---|
| Asset Brief Manager | Requirements, art direction, budgets, acceptance criteria |
| Provider Registry | Model identity, version, license, runtime, hardware requirements |
| Generation Orchestrator | Job graph, queue, retries, cancellation, state |
| Blender Worker | Deterministic scene operations, cleanup, rigging integration, export |
| Asset QA | Structural checks, deformation checks, export/re-import checks |
| Asset Archive | Intermediates, final artifacts, provenance, review history |
| Bevy Adapter | Asset registration and engine-version-specific validation |

## Suggested job states

draft -> awaiting_approval -> queued -> generating -> processing -> validating -> awaiting_visual_review -> approved -> exported -> integrated

Failure and cancellation states must preserve logs and intermediate artifacts. A failed job must never replace an already approved asset.

## First implementation slices

1. Provider capability inventory and local hardware discovery.
2. Asset job manifest and artifact/provenance schema.
3. Blender worker contract and isolated execution boundary.
4. One static prop vertical slice: reference image -> 3D generation -> Blender cleanup -> GLB -> Bevy load test.
5. One humanoid vertical slice: character -> topology/UV -> rig -> Idle/Walk -> GLB -> Bevy animation playback.
6. Evaluation fixtures for mesh quality, deformation, animation, export integrity, and reproducibility.

Start with a static prop to validate the pipeline, then move to a humanoid. Character rigging and animation should not be the first end-to-end integration because they introduce several coupled quality constraints.


## Asset Project workspace and local production agent

### Product workflow

Asset production is a first-class project type in the CRAI UI. It is separate from ordinary code workspaces and conversation archives, while still allowing an Asset Project to be associated with a game/code project.

1. The user creates an Asset Project in the UI and gives it a name, target game project (optional), art direction, and output policy.
2. The user selects **Register local directory**. The paired CRAI Local Asset Agent opens a native Windows folder picker and registers the selected directory. The browser must not attempt to browse arbitrary local paths or launch Blender itself.
3. The UI shows the registered directory label, agent connection/health, Blender version, available disk space, and project status. The agent retains the canonical filesystem path locally; the cloud backend stores an opaque directory registration ID and user-visible label, not a server-side filesystem path.
4. The user writes a production brief or a follow-up change request in the Asset Project conversation.
5. CRAI creates a structured asset job, plan, expected outputs, and acceptance criteria. The user reviews and approves the job before execution.
6. The backend queues the approved job. The paired local agent receives it through an authenticated outbound connection, creates a per-job working copy, and invokes the configured local Blender executable in a separate process.
7. The agent streams structured progress, logs, and preview renders to CRAI. The UI presents job state, previews, generated files, QA findings, and revision history.
8. The user reviews the result and can approve it or submit additional instructions. A revision must branch from the selected prior .blend checkpoint and preserve the previous approved revision.
9. Only after user approval may the agent promote outputs into the Asset Project's approved/final directory or copy an approved asset into a linked game project's asset directory.

### Deployment topology: Windows-native local execution

The supported CRAI product topology runs the Backend, Frontend, generation runtime, embedding runtime, Asset Agent, Blender, and Bevy validation on the Windows workstation. The local services communicate over loopback or an explicitly configured trusted Windows network endpoint.

- The Backend owns orchestration, local persistence, Knowledge, Agent, and Asset APIs.
- The Frontend connects to the configured CRAI Backend endpoint.
- llama.cpp generation and embedding processes run as native Windows processes.
- The paired Asset Agent opens native folder pickers and supervises Blender, Cargo, Python, and Bevy jobs.
- No remote host is expected to access a local Windows path or launch local desktop applications.
### Asset Project UI

The Asset Project workspace should include:

- Project creation and type selection: Code Project, Knowledge Project, or Asset Project (do not overload an ordinary code workspace with asset-only controls).
- Local directory registration and agent pairing status, including disconnected, paired, busy, and needs-attention states.
- Blender installation/version status and a preflight check before a job can be queued.
- Asset brief editor: asset type, visual references, art direction, dimensions/scale, target engine, polygon/texture budgets, rig profile, animation list, collision policy, and output formats.
- Production conversation scoped to the Asset Project. Follow-up messages create a new revision of the selected asset/job rather than an unrelated fresh generation.
- Job timeline with plan approval, execution progress, cancellation, logs, QA results, and failure diagnostics.
- Preview area for rendered turntables/images and a 3D preview when a supported viewer is available. A preview is not a substitute for opening the native .blend file.
- Revision browser showing source .blend checkpoint, generated GLB, textures, script/provider versions, and differences between revisions.
- Explicit actions: Approve Plan, Start Production, Cancel Job, Request Revision, Approve Asset, and Promote to Game Project.
- Clear separation between draft, working, review, approved, and exported assets. Never overwrite an approved revision during a new attempt.

### Local agent execution and safety

Blender Python is arbitrary code execution. The local agent must not execute unrestricted model-generated Python merely because a job was approved.

- The initial implementation should use versioned, reviewed Blender automation scripts with validated JSON parameters. The model may select operations and provide bounded parameters; it must not provide arbitrary executable source as the default path.
- Run Blender as a child process outside the CRAI backend, under a dedicated low-privilege Windows identity where practical.
- Use per-job working directories, explicit input/output allowlists, process timeouts, memory/disk limits, cancellation, and process-tree termination.
- Do not pass user secrets or the full user environment to Blender. Network access should be disabled for the worker where practical.
- Require explicit approval of the job plan before execution. Any future arbitrary-script mode requires a separate warning, approval, and stronger OS-level isolation; it must not reuse the Compiler Feedback executor or broaden its Cargo-only allowlist.
- Record requester, device identity, approval, job manifest hash, script package revision, Blender binary/version, input hashes, output hashes, exit code, logs, and timestamps in an auditable job record.
- Do not delete source files, modify unrelated files, or replace approved outputs automatically. Promote/copy operations must be explicit and hash-guarded.
- Disconnects must not corrupt jobs: the agent persists job state locally and reconciles it with the backend on reconnect. Duplicate job delivery must be idempotent.

### Initial data and API contracts (planned, not implemented)

The first implementation should define durable contracts before adding UI actions:

- Asset Project metadata: project type, target game project ID, local agent device ID, opaque directory registration ID, display label, output layout, and settings version.
- Asset job manifest: job ID, project ID, parent revision ID, user brief, normalized plan, validated parameters, expected artifacts, approval state, provider/script versions, and resource limits.
- Job event: monotonic event sequence, state, progress, message, timestamp, and optional log/artifact reference.
- Artifact record: artifact ID, job/revision ID, relative path, media/type, size, SHA-256, preview reference, approval state, and provenance.
- Revision record: parent revision, source checkpoint, changed instructions, generated artifacts, QA report, and user decision.

Suggested API families (names are provisional until implementation and API conventions are reviewed):

- `/api/asset-projects`: create/list/update Asset Projects.
- `/api/asset-projects/{id}/agent-pairing`: begin, complete, inspect, and revoke local-agent pairing.
- `/api/asset-projects/{id}/directory-registration`: request native folder selection and inspect registered directory metadata.
- `/api/asset-projects/{id}/jobs`: create, list, approve, cancel, and request a revision.
- `/api/asset-jobs/{job_id}/events`: retrieve job events and progress.
- `/api/asset-jobs/{job_id}/artifacts`: list and retrieve generated artifacts/previews.
- `/api/asset-revisions/{revision_id}/approve`: approve a revision.
- `/api/asset-revisions/{revision_id}/promote`: explicitly promote approved outputs to a linked game project.

These routes are design proposals, not existing endpoints. API authentication, authorization, device pairing, artifact transfer limits, and audit semantics must be designed before implementation.

### Delivery slices

1. **Contracts and persistence:** Asset Project type, job/revision/artifact schemas, lifecycle transitions, and migration tests.
2. **Windows Local Asset Agent skeleton:** pairing, native folder picker, local path registry, Blender discovery, health reporting, and outbound connection. No script execution yet.
3. **UI Asset Project workspace:** create/select Asset Project, register directory through the paired agent, show agent/Blender status, and maintain project-scoped production conversations.
4. **Safe Blender worker:** fixed script package, validated parameters, per-job work directory, process lifecycle, logs, cancellation, and artifact return.
5. **Review and revision loop:** preview, QA report, revision-from-checkpoint, user approval, and immutable approved revisions.
6. **First end-to-end vertical slice:** create a simple static prop, inspect it in Blender, export GLB, and verify it in the target Bevy project.
7. **Humanoid character pipeline:** mesh/UV/material, skeleton/weights, Idle/Walk/Run, collision/ragdoll setup, GLB export, and Bevy playback validation.

The first milestone is not autonomous high-end character generation. It is a reliable UI-to-local-agent-to-Blender round trip with safe directory registration, reviewable outputs, and repeatable revisions.


## Implementation update (2026-12-10)

The Asset Intelligence expansion adds:
- An approval-gated Image Intelligence job for Text-to-Image, Concept Art, and individual PBR map images, backed by a separately configured ComfyUI API workflow.
- Provider model/seed/prompt/output-hash provenance and generated PNG/report artifacts.
- A Blender Material Builder job that resolves project-relative source textures, preserves or generates UVs, binds Base Color and optional Normal/Roughness/Metallic/AO maps with explicit color-space handling, runs structural QA, and exports .blend/.glb.
- An Asset Archive view derived from project job artifacts; it does not yet provide independent cross-job asset identity, semantic tagging, or promotion lifecycle.

These additions are code-integrated but still require Windows Agent, ComfyUI, Blender, GLB, and Bevy runtime verification. A configured provider and model workflow are prerequisites for image generation.
