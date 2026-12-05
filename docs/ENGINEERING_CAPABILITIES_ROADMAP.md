# CRAI Engineering Capabilities Roadmap

## Purpose

This document tracks the transition from a knowledge assistant to a user-supervised engineering agent. It records verified repository capabilities separately from planned work. It does not create a new Phase or renumber the existing Phase 0-18 roadmap.


## Recent repository updates (2026-11-23)

- **Persistent Agent execution state:** Agent Runs now persist a versioned execution plan, current stage, round/action cursor, stage budget, deadline, and revision. Action checkpoints update the cursor in the same SQLite transaction. Existing runs are lazily backfilled when resumed.
- **Bounded iterative orchestration:** Tool feedback can continue for up to three additional cycles after the initial follow-up, while preserving the twelve-action and one-hour run limits. Additional actions extend the persisted second-round plan; completed checkpoints are skipped on resume. Cancellation is checked between cycles and before final synthesis.
- **DAG Agent Execution Scheduler and task-scoped state:** the Project Task DAG now dispatches 1 to 4 independent ready tasks per project, subject to a project-wide active lease cap. The persistent worker is opt-in: an explicit Start / Continue action enables it for that project, after which it scans every 15 seconds and dispatches later dependency-ready waves. Stop disables new dispatches without cancelling active runs; `CRAI_DAG_WORKER_ENABLED=0` disables the worker globally. Each claim receives a durable dispatch lease and launches a separate Agent Run concurrently through the normal chat/action pipeline. Dispatch leases bind to Agent Run IDs, survive approval waits, resume with checkpoints, and fail safely on worker errors or expiry. Task-scoped role state is persisted independently from run-wide state and exposed in Run details. A task advances to `implemented` only when the Agent Run reaches user-verification state; a plain completed response does not silently complete the project task. This is bounded concurrent orchestration, not an unlimited worker pool. Reviewer and Tester always receive separate evidence-isolated role requests; distinct configured runtimes run concurrently, while a shared runtime processes them sequentially. Separate role URLs are required for distinct model judgments. Model inference can still queue when multiple runs share a llama.cpp server configured with one slot; server-side parallel slots determine actual inference concurrency.
- **Multi-Model Conflict Consensus:** Reviewer and Tester now emit bounded `<crai_findings>` records with unique IDs, normalized topics, severity, claims, and mandatory evidence references. The orchestrator groups findings by topic and marks corroborated claims, conflicts, and single-source observations before Developer arbitration. Consensus is evidence aggregation, not proof or majority voting; conflicting findings remain visible and require evidence-based reconciliation.
- **Agent-initiated Asset Jobs and runtime QA:** approval-gated Asset Jobs cover static props, humanoid characters, image-to-3D, and Bevy GLB checks. Humanoid QA evaluates Idle/Walk/Run on matching armatures at start/mid/end frames, detects non-finite transforms, and samples evaluated mesh-local vertices from Armature-modified meshes, excluding root/object motion from deformation comparisons to verify actual Walk/Run deformation rather than merely checking that bones have keyframes. Its Action/ActionSlot/Channelbag reader supports Blender 4.4/4.5 slotted Actions and Blender 5.0+, where the legacy `action.fcurves` API has been removed. Bevy QA loads the GLB, requires at least one glTF mesh asset, selects its default/first scene, spawns it through `SceneSpawner`, and requires a ready non-empty entity instance with at least one finite Transform and no invalid Transform values. This is scene-import/spawn verification, not visual rendering, gameplay simulation, collision validation, or Bevy animation playback. Every stage still requires a paired Asset Agent and explicit workspace approval.
- **Fingerprint-aware Self-Repair:** repair attempts persist SHA-256 fingerprints and distinct-attempt limits. A project-scoped strategy memory now records failure class, selected strategy, and outcome. Compile/type errors, test failures, Blender animation/skin-weight issues, Bevy scene failures, dependency conflicts, and patch rejection each map to a bounded repair strategy. Prior strategies are ranked by verified-success count and injected into later repair prompts. Permission/policy, cancellation, timeout, output-limit and unknown failures remain non-actionable. A strategy is learned as successful only when post-failure verification evidence exists; approval-pending and user-verification-pending outcomes remain pending rather than being counted as successes.
- **Project experience recall:** relevant historical action outcomes are injected into follow-up context as untrusted evidence, alongside the existing user-authored Cognitive Profile and explicit cognitive experiences.
- **Permission-gated compiler action:** the Agent Action Protocol now exposes `run_compiler_check()`, which delegates only to the existing fixed Cargo Check endpoint and requires a valid one-time project-scoped `process.execute` grant.
- **Approved development Toolchain Jobs:** the Agent can request allowlisted jobs through `request_toolchain_job`; jobs remain `awaiting_approval` until a user approves them in Asset Workspace. The paired Windows Asset Agent supports Cargo Build/Test/Run, project-defined Game E2E, npm Build/Lint/Test, and Python pytest. Game E2E runs `cargo test --locked --workspace --test crai_e2e -- --nocapture` and performs a bounded workspace scan for `tests/crai_e2e.rs` targets. The combined harness must declare test functions for startup, scene spawn, player input, and gameplay interaction. This is a structural coverage gate only; the actual game behavior is verified by the test code and Cargo result. Jobs retain explicit approval, bounded arguments, a 15-minute timeout, cancellation polling, process-tree termination, and JSON reports. npm dependency installation is intentionally not performed.
- **CI policy:** commits in this implementation slice use `[skip ci]`; repository compilation and automated tests have not been executed in this session and remain NOT ASSESSED.

## Recent repository updates (2026-11-21)

- **Knowledge Pipeline integration:** the backend uses a single Knowledge root resolver for pipeline source/catalog paths and exposes the active pipeline status through the existing Knowledge API. The default Knowledge directory is derived from `CRAI_HOME`, with `CRAI_KNOWLEDGE_DIR`, `CRAI_KNOWLEDGE_SOURCE_DIR`, and `CRAI_KNOWLEDGE_CATALOG_DIR` overrides.
- **Runtime-aware context budgeting:** chat and Agent follow-up requests share the context budget manager. It reads the live `n_ctx` from llama.cpp `GET /props`, uses `POST /tokenize` where available, and records the estimate, output reservation, and trimmed optional context blocks in `crai_context_budget`. If runtime metadata or tokenization is unavailable, it logs a warning and uses conservative fallback behavior.
- **Completion policy:** the requested completion ceiling remains **24,576 tokens** across response modes and Agent follow-ups. This is a request cap, not a promise that a smaller runtime context can produce 24,576 tokens after prompt tokens are accounted for.
- **Model/runtime selection:** the workstation README's last recorded generation model is Qwen4-35B-A3B Q4_K_M, with Qwen3-Embedding-0.6B for embeddings. These are workstation records, not model identities inferred from repository code; use runtime `/props` to confirm the active model and context window.
- **Project evidence:** project-scoped questions now receive a bounded tree summary even when the wording does not match a project-keyword list. Query term extraction accepts Unicode alphanumeric characters, and inline code-like identifiers absent from collected evidence are marked as unverified.

## Existing capabilities verified in the repository

- Workspace registration and scanning are implemented.
- Workspace scans record file metadata, bounded SHA-256 hashes, and source-language labels for common C/C++, Rust, Python, JavaScript/TypeScript, and shader extensions.
- A read-only project file endpoint returns UTF-8 text files up to 1 MiB after canonical-path containment checks.
- Workspace scan history, file-change observations, snapshots, and diffs have implementation modules.
- Project tasks and project memory are persisted in the Agent database.
- Rust source files are parsed with syn; symbols and use dependencies are persisted for the latest workspace scan.
- Knowledge retrieval and URL-based source acquisition have separate implementations.
- Retrieval evaluation and acquisition-evidence evaluation exist as separate evaluation paths.

These are implementation observations, not claims that the complete end-to-end workflows have passed runtime tests.

## Current limitations

1. Rust source analysis uses syn and C/C++/shader language analysis includes tree-sitter/Naga paths. The current symbol and dependency graph is parser-derived; it is not compiler-grade semantic resolution. C++ templates, overload resolution, macro expansion, type checking and complete cross-translation-unit resolution remain limitations.
2. Call graph, impact and dependency endpoints are implemented over persisted scan analysis. Their accuracy is bounded by the parser's extracted references and must not be described as complete compiler-semantic understanding.
3. Multi-file Patch Batch supports 1-20 project-relative files, explicit approval, expected/proposed SHA-256 checks, write locks, guarded rollback and task association. Full OS-level crash recovery and cross-platform filesystem behavior still require E2E verification.
4. Knowledge supports source discovery, explicit candidate selection, source acquisition, versioning, extraction/claim review and bounded chat-time gap search. It does not autonomously select and ingest sources without user approval.
5. PDF and Office extraction support must be verified against representative documents and the actual deployment dependencies.
6. Domain guidance packs cover Windows Internals, C++/Rust, Graphics/Rendering, Blender, Bevy/Unreal, Shader Engineering, Identity/Directory, Networking, Security Engineering and AI/Knowledge Systems. Packs are prompt guidance, not separately trained models.
7. Workspace read and write operations require project grants and append permission/patch events to a SHA-256 audit chain. Agent Run start, resume, cancellation, finalization and verification attachment are also recorded in that chain, with critical state changes and their audit events committed atomically. The grant-management API currently assumes a trusted local operator; there is no user authentication/identity binding yet. The audit chain is tamper-evident, not immutable against an administrator who can modify the SQLite database and recompute hashes.
8. Process execution has two explicit paths. The backend Compiler Check endpoint invokes only `cargo check --locked --message-format=json` after a one-time project-scoped `process.execute` grant. The paired local Asset Agent executes a separate allowlist of approved Cargo, npm, Python pytest, Blender, and Bevy asset-validation jobs after an explicit per-job approval. These paths are not a general shell API and are not full OS sandboxes: Cargo build scripts/proc-macros, npm scripts, pytest code, Blender Python scripts, and approved Cargo binaries execute under their respective service/worker accounts. Resource isolation, network denial, and stronger OS sandboxing remain incomplete. Knowledge Acquisition uses a separate system-scoped `knowledge.acquire` grant because its current data model is shared rather than project-owned. Search and acquisition mutations are default-deny and audited; this system grant is not interchangeable with project grants.

## Engineering workflow target

The initial operating model is user-supervised:

1. Understand the requested outcome and explicit acceptance criteria.
2. Inspect the connected project and identify relevant files and dependencies.
3. Retrieve project context and version-appropriate technical references.
4. Produce a plan listing intended file changes, rationale, and risks.
5. Generate a patch or complete file contents for review.
6. Report exact changed paths and a concise diff summary.
7. Request a permission-gated Compiler Check or an explicitly approved Toolchain Job when verification is needed.
8. Analyze actual tool output, runtime evidence and user-provided observations, then prepare a follow-up patch when needed.
9. Record task status and verification evidence without claiming an unrun test passed.

The agent must not silently execute arbitrary commands, approve Patch Batches, or claim that builds, tests, Blender scenes, or generated assets passed when the corresponding tool output or runtime evidence is absent.

## Implementation sequence

### A. Workspace language inventory

- Classify source files by extension without claiming semantic parsing.
- Keep Rust semantic analysis behavior unchanged.
- Add explicit tests for language classification.
- Preserve unknown extensions as unclassified rather than guessing.

### B. Multi-language code intelligence

- C, GLSL, and HLSL AST extraction is enabled. WGSL parser integration is implemented through Naga. Python AST extraction covers class/function declarations and import statements. JSON/TOML structural parsing extracts nested keys. YAML/XML are parsed with dedicated grammars and basic mapping/tag symbols are extracted. TypeScript/TSX and JavaScript/JSX now use tree-sitter grammars for exported declarations, classes, interfaces, methods, type aliases, enums, imports/re-exports, calls, and JSX component references. This remains syntax-level extraction, not TypeScript type-checker or compiler-semantic resolution.
- Initial C++ AST extraction is implemented with tree-sitter-cpp for namespaces, classes/structs, enums, function definitions, aliases, and include directives. It is syntax analysis, not compiler semantic analysis.

Add parser-backed analysis incrementally:
- C and C++: translation units, declarations, namespaces, includes, types, and function definitions.
- Python: modules, imports, classes, functions, and decorators.
- Expand TypeScript/JavaScript semantic coverage for decorators, type-reference edges, tsconfig path aliases, dynamic imports, and richer JSX/React patterns; relative imports and NodeNext `.js`-to-`.ts/.tsx` fallback are now resolved. Keep syntax extraction distinct from type-checker results.
- GLSL, HLSL, and WGSL: entry points, resources, bindings, and shader stages.

Prefer established parsers and versioned grammar support over regex-only claims. Persist parser identity/version and analysis errors. Do not silently mix heuristic extraction with parser-backed semantic results.

### C. Project graph and impact analysis

- Resolve symbols across files and project boundaries.
- Build import/include and call/reference edges.
- Identify unresolved or ambiguous references.
- Explain which files may be affected by a proposed change.
- Mark confidence and parser coverage in results.

### D. Task planning and patch workflow

- Project task status now supports planned, in_progress, blocked, failed, implemented, awaiting_user_verification, verified, completed, and cancelled.
- Task lifecycle statuses and allowed transitions are exposed from the same canonical backend rules used by task updates; Studio no longer maintains a duplicate status list.
- Studio returns a ranked execution queue: active work first, then downstream unlock impact, then priority and stable task ID.
- The recommendation includes the selected task and its stored details so an agent can assemble a concrete work package without re-deriving task intent.
- Missing/duplicate dependency references and malformed task details JSON are reported as integrity errors; malformed task metadata is excluded from the execution queue.
- Project-scoped Chat now receives a bounded Task Workflow context containing the canonical lifecycle catalog, next action, ranked queue, dependency integrity warnings, and selected work package.
- Project chat task-context reads require the existing workspace.read grant. Workspace writes remain Patch Batch proposals with explicit approval; the Task scheduler itself never executes processes. The separate Compiler Check endpoint is the only allowlisted process execution path.
- This scheduler ranks and recommends work only. It does not autonomously execute commands, bypass Patch Batch approval, or mark tasks verified.
- GET /api/projects/{id}/file?path=relative/path reads one UTF-8 text file, rejects absolute/traversal paths and paths resolving outside the canonical project root, and enforces a 1 MiB limit. This endpoint is read-only.
- The verified status requires non-empty user-provided verification_evidence (maximum 16,384 characters), stored in task details_json.
- Existing task details are preserved when verification evidence is recorded; non-object details are retained under user_details.
- Store task goal, constraints, acceptance criteria, plan steps, and status.
- Associate every proposed edit with a task and project.
- Generate reviewable diffs and preserve pre-change content before writes.
- Keep user-run build/test verification as an explicit task state; never infer verification from code generation or a completed implementation.
- Store exact commands as suggestions only until a separately secured executor is designed.

### E. Knowledge and domain expansion

- Detect knowledge gaps before answering or planning.
- Search authoritative documentation and record source URL, product/version, retrieval time, and content hash.
- Keep acquisition, extraction, indexing, and retrieval states observable.
- Maintain version-aware domain packs for Windows Internals, C++/Rust, Graphics/Rendering, Blender, Bevy/Unreal, shader engineering, Identity/Directory (including Quest products), Networking, Security Engineering and AI/Knowledge Systems.
- Treat domain packs as curated knowledge sources, not as a substitute for code parsers or task evaluation.

### F. Evaluation

Maintain separate, measurable suites:
- Retrieval quality: Recall@K, Precision@K, MRR, nDCG.
- Source acquisition: URL validation, fetch/archive integrity, extraction coverage, evidence quality.
- Code intelligence: parser coverage, symbol precision/recall, dependency resolution.
- Engineering tasks: requirement coverage, patch correctness, regression rate, user verification outcome.
- Domain tasks: Blender API correctness, shader analysis, engine-specific task completion.

Do not fabricate expected answers or source labels. Build gold cases only from inspected source material or independently reproducible fixtures. Record dataset version, environment, model/runtime identity, and evidence.

## Acceptance criteria for the next milestones

- Workspace inventory reports supported language labels without overstating parser support.
- Each language parser has valid, invalid, and edge-case fixtures.
- Cross-file references include provenance and unresolved-reference reporting.
- Every task-linked generated patch has a task ID, exact path list, and reviewable diff. Standalone patches remain explicitly unlinked.
- No task is marked verified until user-provided execution evidence is recorded.
- Domain capability claims are backed by versioned sources and reproducible evaluation cases.


## Multi-file patch batch implementation

- Added project-scoped patch batches linked to an optional project task.
- A batch contains 1-20 unique normalized project-relative file paths and is bounded to 1 MiB per file / 5 MiB total.
- Proposal creation persists every per-file diff and the batch membership in one SQLite transaction.
- Approval is batch-wide: all member proposals must still be in the proposed state or none are approved.
- Apply requires explicit batch approval, acquires the existing per-proposal locks, validates every current file SHA-256 before the first write, and then applies the set.
- If a later write or database status update fails, already changed files are restored only when their bytes still match the proposed SHA-256. Concurrently changed files are never overwritten by recovery.
- APIs: GET/POST /api/projects/{id}/patch-batches; GET /api/projects/{project_id}/patch-batches/{batch_id}; POST approve, apply and rollback.
- This is a supervised multi-file patch transaction, not an autonomous command runner. It does not execute builds or tests.
- Runtime filesystem fault-injection, crash-window and SQLite failure tests remain required before production use.

 
## Cognitive Core profile and experience memory

- Added a persistent user-authored Cognitive Profile with separate Personality, Philosophy, Communication, and Boundaries JSON sections.
- Added explicit experience records with category, situation, decision, rationale, outcome, tags, and confidence.
- Added profile read/update and experience create/list APIs.
- /api/chat injects bounded profile data into the system context.
- Current explicit user instructions take precedence; profile values are applied only when relevant.
- No automatic personality inference or confidence promotion occurs. This is a persistence/context foundation, not a learned value system or autonomous behavioral policy.
- APIs: GET/PUT /api/cognitive/profile; GET/POST /api/cognitive/experiences.
- Each profile section is limited to 8 KiB; experience fields and tags are bounded.


## Permission grants and execution audit foundation

- Added project-scoped permission schema values for workspace.read, workspace.write, process.execute and knowledge.acquire. workspace.read/workspace.write are issuable normally; process.execute is issuable only with explicit `code_execution_acknowledged=true`, project scope, one-time use, and a 60-second to 1-hour TTL enforced by the backend and UI. knowledge.acquire is managed through the system-scoped grant API, not the project grant API.
- Project grants have a bounded expiry (60 seconds to 30 days), optional one-time consumption, resource scope, and explicit revocation. Shared Knowledge acquisition uses a separate system-scoped grant with the same bounded expiry and explicit revocation.
- Default policy is deny. Applying, batch-applying, and rolling back workspace patches now require an active workspace.write grant in addition to patch approval.
- Added append-only project execution audit records with per-project SHA-256 hash chaining. Audit update/delete is rejected by SQLite triggers.
- Project grant creation, revocation, and consumption are audited in the same database transaction as the grant mutation/consumption. System capability grant, use, and revocation events are also transactionally recorded in an append-only SHA-256 hash chain with a verification endpoint.
- APIs: GET/POST /api/projects/{id}/permission-grants; DELETE /api/projects/{project_id}/permission-grants/{grant_id}; GET /api/projects/{id}/execution-audit and /execution-audit/verify.
- process.execute is enforced only by the dedicated Compiler Check endpoint, which allows `cargo check --locked --message-format=json`; no arbitrary shell, executable, or command arguments are exposed. The UI requires an explicit risk acknowledgement and issues a one-time project-scope grant.
- The current actor identity is local_user because authenticated multi-user identity is not yet implemented. Hash chaining detects accidental/tampered history but is not protection against an administrator who can replace the database and recompute the chain.


## Follow-up integration: cognitive recall and expanded domain routing

- Cognitive chat context now retrieves up to three lexical matches from explicit experience records alongside the user-authored profile. The context is bounded and does not infer traits.
- Domain guidance now includes dedicated Identity/Directory, Networking, Security Engineering, and AI/Knowledge Systems packs in addition to existing platform and engine packs.
- These are implementation changes only; runtime/build validation remains pending.


## Supervised Coding Agent execution loop (implementation status: bounded iterative execution)

The project Chat path uses the semantic workspace index, persistent execution state, bounded iterative tool feedback, permission-gated Compiler Check, and project-scoped experience recall. It remains a supervised agent: model output is untrusted and all workspace writes remain proposals pending explicit approval.

1. **Project code context:** manifest injection is capped at 32 KiB total (16 KiB per file); latest project semantic scan records are ranked with BM25 over file paths, AST symbol names, qualified names and dependency targets, then optionally reranked with the configured embedding provider using cosine similarity and Reciprocal Rank Fusion. Embedding lookup is disabled by default because project metadata may be sensitive; it requires CRAI_PROJECT_CODE_EMBEDDINGS=true, has a 3-second timeout and falls back to BM25. Up to eight candidate files are read beneath the canonical project root. Current SHA-256 is compared with the indexed SHA-256; stale files are re-analyzed in memory through the existing language-aware semantic analyzer before their AST metadata is injected. Source excerpts, symbol metadata and dependency metadata are JSON-encoded, capped at 48 KiB total, and treated as untrusted evidence.
2. **Agent Action Protocol v1:** project Chat accepts a versioned JSON envelope with a strict typed allowlist: inspect_project_file, search_project, search_project_symbols, analyze_symbol_impact, inspect_project_architecture, run_compiler_check, request_toolchain_job, propose_patch_batch, and request_verification. The Toolchain Job action is idempotent per Agent Run action key, creates an approval-gated job in the linked Asset Project, and hydrates the terminal worker result when the run is resumed. `run_compiler_check` delegates to the fixed Compiler Check endpoint and requires the explicit one-time `process.execute` grant. Symbol search and impact analysis use the latest semantic scan, cap each indexed record at 32 KiB measured as UTF-8 bytes and each scan at 2,048 files, retain only bounded top-K results, and explicitly report when the scan is truncated. Static references are not compiler-grade resolution. Unknown fields, unsupported versions, excessive action counts, malformed paths and oversized patch payloads are rejected.
3. **Tool Dispatcher:** bounded UTF-8 file inspection (8 KiB hash-stable chunks, 1 MiB file cap) and bounded lexical project search run beneath the canonical registered project root. Symlinks are not followed during search; canonical targets are checked again for root escape and sensitive credential paths. Git metadata, Terraform state/variable files, cloud service-account credentials, private-key and certificate containers, and common credential directories are excluded from read/search/context/patch paths.
4. **Iterative Agent Orchestration:** the initial model response can inspect/search; tool results are returned through a bounded feedback cycle. The model may request up to three additional feedback cycles, with actions appended to the persisted second-round plan. The storage schema still groups actions into two physical rounds for backward compatibility; this is not an unbounded loop. The run is capped at eight actions per model response, twelve total actions, a one-hour total run deadline, per-stage deadlines, and a 24,576-token maximum completion request per follow-up. A versioned execution-state row stores the plan, current stage, round/action cursor, budget, deadline and revision. Checkpoint updates are atomic with the corresponding action result. Resume skips completed checkpoints, and cancellation is checked between actions, cycles and final synthesis. The shared runtime-aware context budget reads `n_ctx` from llama.cpp `/props`, estimates the assembled prompt with `/tokenize` when available, reserves output space within the live context window, and removes optional context blocks in the order Knowledge retrieval, project evidence, domain guidance, then profile. The request's `max_tokens` policy remains 24,576; actual generation is bounded by the available runtime context.
5. **Automatic Patch Proposal:** multi-file changes are passed to the existing transactional Patch Batch API. Each agent patch file carries the SHA-256 from inspect_project_file; the Patch Batch API rechecks the hash immediately before proposal creation to reject stale model context. For large or partially inspected files, the agent may submit exact expected_text/replacement edits instead of reconstructing the entire file. Each expected_text must match exactly once in the current UTF-8 source, and the API applies edits only after the full-file SHA-256 precondition passes. The API creates reviewable diffs only; approval and workspace.write are still required to apply changes.
6. **Controlled Development Toolchain:** the audited Compiler Check runner remains deliberately narrow: `cargo check --locked --message-format=json`, with a one-time `process.execute` grant, sanitized environment, 120-second timeout, process-tree cleanup and bounded stdout/stderr. The paired Windows Asset Agent separately supports fixed approved jobs for Cargo Build/Test/Run, npm Build/Lint/Test, Python pytest, Blender generation and Bevy reload validation. Each job requires explicit approval and runs with a 15-minute timeout, cancellation polling, process-tree termination and bounded report/log artifacts. npm dependencies are not installed by CRAI. This is still code execution under worker accounts, not full sandboxing; npm scripts and tests can execute project-defined code.
7. **Failure Feedback, Bounded Repair and Experience Memory:** action failures, strict Compiler Check outcomes and user-rejected Patch Batch file paths are stored as project-scoped execution observations and injected into later project Chat when lexically relevant. A failed verification or rejected Patch Batch can trigger one persisted, user-resumed repair follow-up; the model receives bounded compiler diagnostics and current linked Patch Batch states. Any new Patch Batch remains approval-gated, and the one-repair-attempt flag prevents repeated resumes from creating an unbounded repair loop. This is supervised recovery, not autonomous self-modification.
8. **Agent Run Persistence:** bounded generation settings and a sanitized 96 KiB/30-message resume context, typed actions, per-action results and round/index checkpoints, status, cancellation and timestamps are stored in the Agent DB. Project-scoped list/detail APIs expose checkpoint history, repair-attempt state and cancellation state; runs left running beyond the one-hour execution deadline plus a five-minute recovery grace are marked failed with partial checkpoints preserved, and no action is automatically replayed.

Remaining gates:
- Add command-specific tests and verify Cargo/npm/Python/Blender process isolation, environment policy, filesystem boundaries and resource limits on the actual paired Windows worker.
- Strengthen conversation linkage and handle a single oversized required system/latest-user message. Resume storage persists generation settings plus a sanitized message history bounded to 96 KiB and 30 messages. User-triggered resume from durable round/action checkpoints and cooperative cancellation are implemented. Cancellation interrupts model follow-up HTTP requests and is checked between tool actions/cycles. Cancelled runs preserve checkpoints and cannot be resumed. The current database schema represents cancellation as `status='failed'` plus a non-null `cancel_requested_at_unix`; consumers must inspect the cancellation marker/result to distinguish it from an ordinary failed run. Patch Batch creation is idempotent per Agent Run round/action index, and stale-running detection uses the one-hour run deadline plus a five-minute recovery grace rather than automatic replay.
- Extend repair strategy beyond the single persisted resume-repair attempt; add semantic comparison of multiple historical patch attempts and near-duplicate/reverted edit detection. Exact repeated rejected file fingerprints are blocked within the same Agent Run; semantic similarity and cross-run learning remain future work.
- Upgrade sequential role orchestration to independent/parallel specialist agents with isolated execution state, explicit inter-agent messages, conflict arbitration and per-role failure recovery. Current roles remain sequential calls to the same local LLM. The current Architect/Developer/Reviewer/Tester passes are distinct prompts and persisted role events on the shared local LLM; the Asset Agent is a separate paired worker.
- Run backend/frontend local validation and end-to-end verification in the user's environment. GitLab CI remains intentionally skipped; all code added in this slice is NOT ASSESSED until those tests run.

Safety invariants:
- No arbitrary model-generated shell, PowerShell, script or executable command is dispatched. The only direct compiler action is the fixed, permission-gated Cargo Check; other process work goes through the separately approved Toolchain/Asset Agent allowlist.
- Patch proposals are never approved or applied by the model.
- A successful compiler check does not mark a Task verified; explicit user evidence remains required.
- Agent Run status and Experience Memory are project-scoped and read-protected by workspace.read.
- Do not describe CRAI as a complete autonomous coding agent until the remaining gates are implemented and verified.

## Follow-up: security enforcement and audit integrity

- Workspace file reads, scans, semantic/symbol graph views, impact analysis, dependency analysis and call-graph reads now require an explicit `workspace.read` grant.
- Patch proposal, approval and rejection actions are recorded in the per-project audit chain.
- Added an audit verification endpoint that recomputes SHA-256 links in chronological order and identifies the first invalid event.
- Patch application continues to require `workspace.write`. The backend `process.execute` capability is consumed only by the allowlisted Compiler Check endpoint. The paired Asset Agent has a separate per-job approval path for its fixed Cargo/npm/Python/Blender/Bevy allowlist; neither path exposes arbitrary shell execution.
- Runtime/build validation remains pending.


## Frontend Intelligence Core workspace

- Added a unified UI for Cognitive Profile editing and Experience Memory recording/listing.
- Added a Domain Intelligence browser for domain focus areas, source policies and evaluation criteria.
- Added project-scoped Security & Agent Control UI to issue/revoke workspace.read and workspace.write grants, issue acknowledged one-time process.execute grants for the dedicated Compiler Check, inspect audit events and verify the audit hash chain.
- General-purpose shell/process execution is intentionally not exposed; the only execution control is the narrowly allowlisted Compiler Check with a short-lived one-time grant.
- Frontend build and API integration validation remain pending.


## Additional workspace access coverage

- Project manifest and project memory search require workspace.read.
- Snapshot listing, creation and verification require workspace.read; snapshot restore requires workspace.write.
- Workspace scan diff requires workspace.read.
- Chat responses now pass detected Knowledge-gap candidate sets into the Knowledge workspace, where the user can inspect and explicitly acquire them.


## Capability allowlist and patch outcome audit

- Grant issuance permits workspace.read/workspace.write and acknowledged one-time project-scoped process.execute grants with a maximum one-hour TTL; process.execute is consumed only by Compiler Check.
- knowledge.acquire is issued only through the system-scoped grant API. process.execute is grantable only with explicit acknowledgement and is consumed solely by the allowlisted Compiler Check endpoint.
- Successful single-file and batch apply/rollback operations append outcome events to the project audit chain. API responses report whether the outcome event was recorded; permission-consumption events are recorded separately.


## Domain routing evaluation

- Added a deterministic domain-routing smoke suite with 11 representative cases and an API/UI entry point.
- The metric evaluates keyword-to-pack routing only. It does not score model answers, source correctness or specialist competence.


## Patch Batch lifecycle UI

- Added a project-scoped recent Patch Batch listing so proposed, approved and applied work can be reopened after navigating away from a project panel.
- Batch detail retrieval now requires workspace.read.


## Explicit Patch Batch rollback

- Added a batch-level rollback endpoint for successfully applied batches.
- Rollback verifies every file still matches its applied SHA-256 before changing any file.
- Files are restored under per-file locks; a write or database failure triggers hash-guarded compensation back to the proposed content.
- A separate rollback marker preserves the historical batch status while recording the completed rollback and restored file hashes.
- Project UI can reopen a batch and request a supervised rollback.


## Single-file patch authoring UX

- Project Engineering Panel can read an existing workspace file through the bounded read-only endpoint, edit the proposed full content, and create a single-file Patch Batch proposal.
- Advanced JSON input remains available for multi-file proposals.


## Cognitive experience confidence weighting

- Experience retrieval now incorporates the user-supplied confidence value into lexical ranking and includes confidence in the injected example.
- Higher confidence increases relevance weight but does not turn an experience into a universal rule.
- The UI exposes the confidence value instead of assigning a fixed default for every record.


## Project metadata and planning permissions

- Project task, change-history and project-memory reads require workspace.read.
- Project task create/update/schedule, plan creation, project connection changes and project metadata deletion/update require workspace.write.
- Project creation remains an operator-level action because no project-scoped grant exists before creation.


## Multi-domain context routing

- A single question can now activate up to three relevant domain guidance packs, allowing mixed requests such as Rust + Vulkan + GPU rendering to receive cross-domain context.
- Generic questions do not receive domain guidance.
- The deterministic router smoke suite remains single-primary-pack routing; multi-domain behavior has separate unit fixtures.


## Identity domain specialization and profile starter

- Identity/Directory guidance now explicitly covers Quest RMAD, Forest Recovery Console, Identity Defense and Change Auditor with product-version separation.
- Cognitive Profile UI includes an editable starter profile for explanation depth, decision priorities, communication and safety boundaries. The starter is not persisted until the user saves it.


## Project task and planning workspace

- Project Engineering Panel can create tasks, generate bounded plans, transition task states, attach user-provided verification evidence, and update priority/dependency metadata.
- Patch Batch proposals can optionally link to an existing project task.
- A task marked verified still requires explicit user evidence; CRAI does not execute commands or tests to mark it verified.


## Project task and memory audit events

- Task creation, task status transitions, scheduling changes, project-memory writes and plan creation append outcome events to the project audit chain.
- Responses expose an `audit_recorded` boolean when the separate audit append succeeds.


## Snapshot and task audit coverage

- Snapshot creation and restoration append outcome events to the project audit chain.
- Project task, planning, memory and patch lifecycle operations append resource-specific audit events where implemented.
- Permission consumption events remain separate from outcome events. Some outcome audit appends occur after the underlying database/filesystem operation and therefore report `audit_recorded` in the API response rather than rolling back a completed operation if the audit append fails.


## Blender-based Asset Generation Engine (implemented vertical slices; E2E gates pending)

The repository now contains a user-supervised Asset Project workspace and paired local worker. Implemented slices include fixed-script static props, MPFB humanoid base mesh/game-engine rig generation, Stable Fast 3D experimental Windows image-to-3D adapter, artifact upload, evaluated Blender animation/deformation QA, and Bevy GLB mesh/scene-spawn checks. The QA implementations still require execution on the actual paired Windows workstation with Blender 5.0 and each target project's pinned Bevy version. Animation generation/retargeting, visual review, gameplay simulation, robust re-import coverage, and end-to-end user verification remain open.

### Target workflow

1. Capture an asset brief and acceptance criteria: art direction, silhouette, dimensions, target platform, polygon/texture budgets, rig requirements, animation list, and license constraints.
2. Generate or approve reference views and concept images.
3. Generate an initial 3D shape and material/texture candidates with a pluggable local model provider.
4. Run Blender as the deterministic DCC stage: inspect and repair transforms, normals, mesh topology, UVs, materials, texture packing, object naming, origins, and collection structure.
5. Retopologize or simplify the mesh when required; do not assume generated topology is suitable for deformation.
6. Rig humanoid assets with a compatible skeleton, skin weights, and optional IK controls. Validate joint hierarchy and deformation at representative poses.
7. Generate or retarget animation clips such as Idle, Walk, Run, Jump, and interaction actions. Validate clip names, frame ranges, root motion policy, and armature compatibility.
8. Export GLB/glTF and re-import the result in a clean validation scene. Check material references, texture dimensions, mesh bounds, skeleton hierarchy, animation clips, and file size.
9. Register the approved artifact in the connected game project's asset directory with provenance metadata and a reviewable change record.

### Component boundaries

- Asset Brief Manager: stores requirements, references, target budgets, and approval state.
- Model Provider Adapters: separate adapters for image generation, image-to-3D, texture/material generation, auto-rigging, and motion generation. Providers must be independently configurable and replaceable.
- Blender Automation Worker: runs versioned Python scripts against a dedicated working copy and emits structured logs and artifacts.
- Asset QA: performs deterministic geometry, UV, material, rig, animation, export, and re-import checks. Visual review remains a human approval step.
- Asset Archive: stores source references, generated intermediates, final GLB/glTF, texture files, model/provider versions, prompts, license metadata, Blender version, script revision, and QA results.
- Bevy Integration: registers approved assets and animation names in the project. Engine-specific validation must use the project's pinned Bevy version.

### Safety and execution constraints

Blender Python scripts and Toolchain Jobs are executable code. The current Windows Local Asset Agent runs fixed reviewed Blender scripts and an explicit command allowlist under its paired workstation account. Jobs use isolated per-job working directories, explicit approval, cancellation polling, process-tree termination and a 15-minute timeout. This is not yet a full OS sandbox: network denial, strict filesystem mounts, CPU/memory quotas and stronger process isolation remain open. Never dispatch model-generated Python or arbitrary shell commands. Keep the Asset Agent execution boundary separate from the narrowly allowlisted backend Compiler Check endpoint.

### Initial provider candidates for evaluation

- Image-to-3D: Stable Fast 3D (experimental Windows support only).
- Rigging: UniRig and compatible Blender rigging workflows.
- Motion generation: HY-Motion and retargeting workflows.
- DCC automation: Blender Python API.

These are candidates, not selected dependencies or verified production integrations. Evaluate current licenses, commercial-use terms, supported formats, GPU memory, model quality, and compatibility before adoption.

### Acceptance criteria

- A generated character has a clean, documented mesh/UV/material structure and meets a declared polygon and texture budget.
- Rigged characters pass pose-based deformation checks at shoulders, elbows, hips, knees, wrists, and ankles.
- Animation clips have stable naming, frame ranges, root-motion policy, and compatible armature bindings.
- Exported GLB re-imports without missing textures, broken transforms, or lost animation clips.
- Bevy can load the asset using the project's pinned engine version, and the user has visually approved the result.
- Every artifact records its source/provider/license and the exact generation/Blender script versions.
- No asset task is marked verified solely because a model returned a file or Blender exited successfully.


## Asset Project workspace and Windows Local Asset Agent (implemented; verification pending)

- Asset Projects, local directory registration, pairing codes, agent heartbeat, job queueing, explicit approval, cancellation, artifact upload and per-job reports are implemented in the backend and React workspace.
- The paired Windows worker discovers Blender and reports version/health. It receives approved jobs over an authenticated outbound connection; the backend stores opaque directory IDs and display labels rather than workstation paths.
- Implemented asset jobs include static props, MPFB humanoid generation, Stable Fast 3D image-to-3D, and Bevy reload checks. The humanoid path creates a base human and game-engine rig; animation generation/retargeting is not yet implemented.
- Approved Toolchain Jobs include Cargo Test/Build/Run, npm Build/Lint/Test and Python pytest. Cargo requires an existing Cargo.lock; npm requires an existing package lockfile and CRAI does not install dependencies.
- The UI exposes job creation, approval, cancellation, previews, artifacts and QA/reload reports. Asset promotion/revision workflows and full production QA still require additional implementation.
- Blender and toolchain execution happen on the paired workstation, not in the backend API process. Fixed scripts and a command allowlist are used; arbitrary model-generated scripts and arbitrary shell commands are not accepted.
- The presence of an implementation does not prove the worker is paired, dependencies are installed, a job passed, or the generated asset works in the target game. Record Windows/Blender/Bevy verification separately.


## Compiler process-tree cleanup hardening

- Compiler Check terminates the assigned Windows Job Object when the Cargo parent exits, preventing orphaned build-script/proc-macro descendants from keeping inherited output pipes open and blocking reader-thread joins. A Windows regression test covers this lifecycle; execution is pending.
- Windows Compiler Check can additionally enforce a Job Object active-process ceiling with `CRAI_TOOLCHAIN_MAX_PROCESSES` (1–4096). The limit applies to the Cargo process and descendants together; invalid values fail closed before the suspended process is resumed. The default is 64 active processes; `CRAI_TOOLCHAIN_MAX_PROCESSES` can override it from 1 to 4096.

- Agent Run cancellation is polled during model follow-up HTTP requests as well as between actions and stages; cancellation drops the pending request instead of waiting for the full model timeout.

- Stale Agent Run recovery is now recorded as `agent_run.stale_recovered` in the same SQLite transaction as the failed-state transition; audit failure rolls back the transition and checkpoints remain untouched.

- The one-time repair-attempt claim appends `agent_run.repair_claimed` in the same transaction; an audit failure rolls back the claim so the durable state cannot consume an unrecorded repair attempt.

- Compiler Check evidence is now single-use across Agent Runs: a durable check-to-run link prevents the same check from being reused to validate unrelated work, and the link commits atomically with the verification result and audit event.


## Knowledge pipeline reliability and activation hardening (2026-11-21)

- Embedding generation streams the generation JSONL file and retains only a bounded input batch instead of materializing every chunk body in memory.
- Embedding cache reads are line-streamed. Cached vector records are moved into the retrieval index rather than cloned into a second full vector allocation.
- Each completed embedding batch is persisted as an atomic, model-scoped checkpoint. A later sync can reuse checkpointed chunk IDs after interruption.
- Checkpoint files are removed only after the new generation has been activated successfully.
- The final generation embedding artifact is pruned to the current generation's chunk IDs; stale vectors from deleted or modified-outdated documents are not copied forward.
- When an embedding provider is configured but embedding preparation fails, activation is aborted. The previous active generation remains selected and the checkpoint remains available for retry.
- Before activation, the loaded vector index must contain exactly one vector for every current chunk. A missing or incomplete vector index blocks activation instead of silently degrading a configured hybrid generation to BM25.
- Knowledge source, catalog, and evaluation storage roots now support platform-appropriate defaults and explicit environment-variable overrides:
  - `CRAI_KNOWLEDGE_DIR`
  - `CRAI_KNOWLEDGE_SOURCE_DIR`
  - `CRAI_KNOWLEDGE_CATALOG_DIR`
  - `CRAI_EVALUATION_DIR`
  - `CRAI_EVALUATION_DATASET_DIR`
  - `CRAI_DATA_DIR`

### Verification still required

- Run `cargo fmt --check`, `cargo test --locked`, and `cargo build --release --locked` on the updated master revision.
- Use a small fixture to interrupt embedding generation between batches, restart it, and confirm only missing chunk IDs are embedded.
- Verify model changes use a different checkpoint namespace and cannot reuse incompatible vectors.
- Verify source deletion/modification prunes stale embeddings from the next generation.
- Verify an embedding-provider failure and a deliberately incomplete embedding artifact both leave the previous active generation unchanged.
- Run the full 658,502-chunk corpus only after the small-fixture recovery tests pass and disk/RAM headroom is confirmed.


## Engineering Intelligence Expansion: 10 capability increments (2026-11-28)

The following work extends existing CRAI capabilities rather than duplicating them. Existing task planning, DAG dispatch, role arbitration, configurable role runtimes, bounded repair, experience recall, execution budgets, and completion gates remain the foundation.

1. **Deterministic Execution Risk Preflight** — score missing task evidence, incomplete plans, stale/partial workspace scans, and prior failed dispatches before execution. Advisory only; it does not block or mutate dispatches. Initial implementation is present in `backend/src/execution_risk.rs`; runtime/build verification is pending.
2. **Adaptive Replanning Engine** — revise only unstarted DAG work after new evidence, preserve completed/approved work, and record plan revisions with reasons.
3. **Capability-Aware Agent Router** — select configured role runtimes using task domain, observed model identity, endpoint health, and bounded capacity; never infer independence from labels alone.
4. **Inter-Agent Message and Evidence Bus** — persist typed, task-scoped messages and evidence references with sender/recipient, sequence, and lease fencing.
5. **Semantic Repair Lineage** — compare patch attempts across runs, detect near-duplicate/reverted edits, and reuse strategies only when preconditions and verification provenance match.
6. **Resource-Aware Runtime Scheduler** — coordinate CPU, RAM, GPU, context, and inference-slot budgets with backpressure and cancellation-aware admission.
7. **Acceptance-to-Test Traceability** — map each acceptance criterion to a verification method, concrete test/evidence, and explicit uncovered-criterion report.
8. **Independent Completion Judge** — evaluate the acceptance/evidence matrix independently of the Developer and distinguish passed, failed, blocked, and insufficient-evidence outcomes.
9. **Experience Memory Evaluation and Lifecycle** — add retrieval precision fixtures, cross-run/task provenance, retention/export controls, and anti-pattern regression tests.
10. **Engineering Observability and Fault-Injection Harness** — expose scheduler/agent metrics, trace IDs, lease churn, starvation, retry exhaustion, and reproducible crash/concurrency scenarios.

Implementation is incremental. A capability is not considered complete until its unit/integration tests and the relevant local E2E or fault-injection checks pass. GitLab CI is intentionally skipped for this development stream; local verification must be recorded separately.


### 2. Adaptive Replanning Engine — initial implementation

- Added immutable, revisioned plan snapshots with a base-revision link and trigger/reason audit metadata.
- Added optimistic concurrency through `expected_revision`.
- Replanning is restricted to `planned` and `blocked` tasks; active dispatch leases and all other lifecycle states are protected.
- Supports bounded updates to priority, dependencies, acceptance criteria, plan steps, test plan, and related files.
- Validates the complete dependency graph before committing changes; missing, duplicate, self, and cyclic dependencies are rejected.
- Replanning does not dispatch work. The existing verified-task transition and lease-backed DAG scheduler remain authoritative.
- API: `POST /api/projects/{project_id}/replan`; history: `GET /api/projects/{project_id}/replan`.
- Unit tests cover valid DAGs, cycles, missing dependencies, and duplicate dependencies. Runtime/build verification remains required.


### 3. Capability-Aware Agent Router — initial policy integration

- Added a deterministic role-to-capability policy for Architect, Developer, Reviewer, Tester, and the paired-workstation Asset Agent.
- Task intent can add secondary requirements (for example, implementation plus verification) without silently changing the assigned role.
- Reviewer and Tester are marked isolation-required; an explicitly configured specialist endpoint resolving to the shared primary runtime is rejected rather than treated as independent.
- Asset Agent is explicitly excluded from model-runtime routing.
- The policy is integrated into Agent Run follow-up invocation. This is a policy foundation, not yet health/capacity-based multi-endpoint selection; runtime health scoring and bounded capacity selection remain follow-up work.
- Unit tests cover role mapping, secondary capabilities, specialist isolation, Asset Agent routing, and unknown-role rejection. Execution remains pending.


### 4. Inter-Agent Message and Evidence Bus — initial durable implementation

- Added append-only, task-scoped Agent messages with a per-run/task monotonic sequence.
- Messages carry sender/recipient role, a closed message-type vocabulary, body, dispatch identity, lease epoch, and bounded typed evidence references.
- Publishing requires a live dispatch lease whose project, task, run, owner, epoch, status, and assigned sender role all match. Stale or reassigned workers are rejected.
- Message insertion and the project execution audit-chain event commit in the same SQLite transaction.
- Added authenticated publish/list APIs:
  - `POST /api/projects/{project_id}/agent-runs/{run_id}/messages`
  - `GET /api/projects/{project_id}/agent-runs/{run_id}/messages?task_id=...`
- Evidence references are locators and metadata, not proof that the referenced artifact still exists or is authentic. Consumers must resolve and verify evidence before relying on it.
- Initial API supports Architect, Developer, Reviewer, and Tester. Asset Agent remains a paired-workstation workflow and is not impersonated as a model role.
- Unit tests cover evidence schema bounds, digest format, and closed role/type sets. Runtime/build and concurrent-writer verification remain pending.
