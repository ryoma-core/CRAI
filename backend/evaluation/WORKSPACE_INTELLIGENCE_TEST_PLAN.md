# Workspace Intelligence Integration Test Plan

This plan is committed with the initial call-graph, project-manifest, planning, and experience-memory API implementation.

## Scope

- `GET /api/projects/{id}/call-graph`
- `GET /api/projects/{id}/manifest`
- `POST /api/projects/{id}/memory`
- `GET /api/projects/{id}/memory`
- `POST /api/projects/{id}/plan`
- Existing project task state APIs used by generated plans.

## Required validation before release

1. Run `cargo fmt --check` and `cargo fmt` if formatting changes are needed.
2. Run `cargo check` and `cargo test` from `backend/`.
3. Run `cargo build --release`.
4. Start the backend against a disposable SQLite database and create a project with a connected temporary workspace.
5. Run a workspace scan containing:
   - Rust functions with direct calls and method calls.
   - C++ functions with qualified calls and overloads.
   - A Cargo workspace with multiple members.
   - A package.json with scripts and dependencies.
   - CMakeLists.txt and Makefile examples.
6. Verify call-graph response shape, symbol filter behavior, depth bounds, output limit, malformed semantic record handling, and empty-scan behavior.
7. Verify manifest discovery for present/missing files, invalid TOML/JSON, files larger than 1 MiB, and nested build manifests.
8. Verify memory create, upsert, list, search, Unicode payloads, 64 KiB boundary, project isolation, and SQL wildcard escaping behavior.
9. Verify plan creation is transactional, rejects invalid step counts/lengths, and creates tasks in stable sequence order.
10. Verify planning never executes commands or edits workspace files. Any future patch execution must continue to require explicit approval.

## Known limitations to track

- Call references are syntax-derived, not compiler-resolved. Overloads, receiver dispatch, macros, function pointers, and dynamic calls may be missing.
- The call graph currently reports source scope labels, not stable symbol IDs; depth traversal can therefore be incomplete where scope labels differ from query names.
- Manifest discovery currently examines root-level Cargo.toml, CMakeLists.txt, Makefile, package.json, pyproject.toml, requirements.txt, and go.mod. CMake and Make are only inventoried, not evaluated.
- Memory search is substring-based and must be upgraded to token-aware/ranked retrieval if experience memory grows materially.
- Project planning persists tasks only. It does not provide an autonomous executor, and this is intentional until approval, cancellation, and recovery semantics are implemented.

## Not executed for this commit

No formatter, compiler, unit test, integration test, release build, or Evaluation Harness run was performed during implementation. All checks above remain pending.

## Dependency graph extension (2026-11-19)

The dependency report now includes bounded cycle paths and orphan-file candidates.

- Cycle detection uses a color-marked depth-first traversal over resolved workspace file edges.
- The report returns at most 100 cycles and exposes the configured limit/truncation indicator.
- Orphan files are semantic files with neither resolved incoming nor outgoing file edges.
- Orphan classification is a graph-isolation signal only; it is not proof of dead code or unused files.
- Unresolved imports, external/system dependencies, and compiler search paths are excluded from graph topology.

### Required tests

- Direct self-cycle, two-node cycle, and multi-node cycle.
- Acyclic chain and disconnected isolated file.
- Multiple independent cycles and result-limit behavior.
- Duplicate dependency records and unresolved targets.
- Path normalization for slash and backslash separators.
- Empty semantic index and malformed analysis JSON.
- Large/deep graph behavior to check traversal stack limits.

### Verification status

- Added unit tests for indirect cycle detection, acyclic graphs, and cycle result limits.
- GitLab repository update committed directly to master with `[skip ci]`.
- Rust formatting, compilation, unit tests, integration tests, and runtime API checks were not executed in this environment. They remain required before release.


## Experience memory search extension (2026-11-19)

- Added `GET /api/projects/{id}/memory/search?q=...` with a bounded result limit (1-100).
- Search is project-scoped and checks at most the 2,000 most recently updated memory records.
- Ranking is a case-insensitive token occurrence-count heuristic over memory type, key, and serialized content. It is explicitly not BM25 or semantic retrieval.
- Query input is split into at most 16 terms; empty and oversized queries are rejected.
- Search does not use SQL LIKE, so wildcard characters are treated as ordinary text.
- Existing `GET /memory` pagination and `POST /memory` upsert behavior remain unchanged.

### Required memory-search tests

- Empty, whitespace-only, oversized, Unicode, punctuation, and multi-token queries.
- Case-insensitive matching and deterministic tie ordering.
- Wildcard-like input (`%`, `_`) treated literally.
- Project isolation and unknown-project response.
- Result limit clamping and 2,000-record candidate cap.
- Malformed JSON content fallback and large memory payload behavior.
- Search ranking does not claim semantic relevance; compare against a future labeled memory-recall dataset.

### Dependency graph robustness follow-up

- Cycle traversal was changed to an explicit DFS frame stack to avoid recursive call-stack growth.
- Added a 4,000-node acyclic chain unit fixture.
- Validate self-loops, overlapping cycles, duplicate edges, 100-cycle cap, and very large/deep graphs.

### Verification status

- Memory search endpoint and route were committed directly to master with `[skip ci]`.
- Dependency traversal robustness fix and deep-chain fixture were committed directly to master with `[skip ci]`.
- No CI pipeline was requested or run. `cargo fmt --check`, `cargo check`, `cargo test`, and runtime HTTP/SQLite integration tests remain pending.


## Build manifest analysis extension (2026-11-19)

- Cargo.toml summaries now expose package name/version/edition/build script, dependency and feature counts, workspace member/default-member declarations, resolver, and workspace dependency count.
- Cargo.lock, CMakePresets.json, pnpm-workspace.yaml, Directory.Build.props/targets, and global.json are included in the root manifest inventory.
- package.json summaries now include packageManager, production/development dependency counts, scripts, and npm workspace package declarations.
- TOML and JSON manifests are parsed structurally; Make/CMake/MSBuild/pnpm YAML remain inventory-only.
- Cargo workspace glob patterns are reported but not expanded. No Cargo metadata command is executed.

### Required manifest tests

- Virtual Cargo workspace and package-plus-workspace root.
- Workspace members, default-members, resolver, workspace.dependencies, and glob patterns.
- Invalid TOML/JSON, missing files, non-UTF-8 files, and the 1 MiB limit.
- npm workspaces array and object form, packageManager, and dependency counts.
- Cargo.lock and CMake/MSBuild auxiliary manifest discovery.
- Ensure manifest inspection remains read-only and does not execute build tools.

## Database configuration review

The current Agent database pool is SQLite with WAL journaling, foreign-key enforcement, a five-second busy timeout, and a single pooled connection. This is conservative for local operation and serializes database work; concurrency/load behavior should be measured before increasing the pool size. The project memory/task tables use project-scoped foreign keys and uniqueness for memory upserts. No schema migration was needed for the current graph and memory-search changes.


## Route registration review

- Removed a pre-existing duplicate registration of `GET /api/projects/{id}/memory`; the primary route already combines GET and POST.
- The dedicated `GET /api/projects/{id}/memory/search` route remains separate.
- Runtime router construction and HTTP smoke tests are still required to verify the complete route table.


## Project chat and Task Workflow context integration (2026-11-20)

- Verify project-scoped chat rejects missing/revoked workspace.read permission before reading project Task context.
- Verify chat context includes the same canonical lifecycle catalog and ranked execution queue as the Studio endpoint.
- Verify the work package includes intent, acceptance criteria, constraints, plan steps, related files, and test plan when present.
- Verify large work-package fields are bounded and represented with an omission marker rather than unbounded prompt injection.
- Verify ordinary non-project conversations are unaffected.
- Verify the prompt explicitly preserves Patch Batch approval and user-provided verification evidence requirements.

## Studio execution-queue and task-integrity extension (2026-11-20)

- Verify the canonical task status/transition catalog matches the task update endpoint.
- Verify scheduler order: in-progress first, then downstream unlock impact, then priority and stable ID.
- Verify malformed details JSON is excluded from the queue and reported as an integrity issue.
- Verify missing and duplicate dependency references are surfaced and prevent a clean next-step recommendation.
- Verify the selected task payload includes persisted task details for downstream work-package assembly.
- These checks are pure-function tests where possible; no CI pipeline is required for local execution.

## Agent task dependency and scheduling extension (2026-11-19)

- Added per-task priority metadata (1 highest through 5 lowest) and same-project `depends_on` references in existing `details_json`; no schema migration is required.
- Added `PUT /api/projects/{project_id}/tasks/{task_id}/schedule` to validate and save scheduling metadata.
- Added `GET /api/projects/{id}/tasks/ready` to return planned/in-progress tasks whose dependencies are completed or verified, ordered by priority.
- Dependency assignment rejects missing/cross-project IDs, duplicate IDs, self-dependency, and detected cycles.
- Existing task status transitions and user verification evidence requirements are unchanged.

### Required tests
- Valid linear and branching dependency graphs.
- Self-loop, two-node, and longer cycles; cycle introduced by updating an existing graph.
- Missing and cross-project dependency IDs; duplicate IDs; empty dependencies.
- Priority bounds (1 and 5 accepted, 0 and 6 rejected), default priority.
- Ready-task filtering for planned, in-progress, blocked, failed, completed, and verified statuses.
- Ensure dependencies are considered satisfied only by completed/verified tasks.
- Concurrent schedule updates and SQLite transaction behavior.

### Verification status
- Handler and route code committed directly to master with `[skip ci]`.
- No Cargo formatter/compiler/tests or HTTP integration tests were run. Treat the API as pending compilation and runtime verification.


## Patch crash-recovery hardening (2026-11-19)

- Removed implicit five-minute lock deletion from normal lock acquisition. A slow active operation must not have its lock stolen.
- Added read-only `GET /api/projects/{id}/patches/recovery` to inspect locks and classify on-disk content as original, proposed, diverged, unreadable, or unavailable.
- Added explicit `POST /api/projects/{project_id}/patches/{patch_id}/recover`. It requires `confirm_process_stopped: true`, a lock older than five minutes, and verifies the current file hash against the stored original/proposed hashes before reconciliation.
- If the file matches the proposed hash while the proposal is still approved, recovery marks the already-approved proposal applied. If it matches original, recovery only releases the stale lock. Diverged content is never overwritten and requires manual investigation.
- Recovery never creates, approves, or applies a new patch. Original user approval remains mandatory.

### Required crash-recovery tests
- Crash before temp write, after temp write, after backup, after atomic rename, and after file rename but before DB status update.
- Active lock younger than five minutes cannot be recovered.
- Recovery requires explicit stopped-process confirmation.
- Recovery requires a valid project-scoped `workspace.write` grant; `workspace.read` alone must not release a lock or reconcile proposal state.
- Agent Run list/detail GET handlers must be strictly read-only: stale-run recovery, status transitions and audit writes must occur only through an explicitly authorized write path (for example, resume/recovery), never as a side effect of a read request.
- The explicit stale Agent Run recovery endpoint requires workspace.write, only transitions runs older than 900 seconds, preserves completed checkpoints, never replays actions, and reports the number of recovered runs. Repeated calls must be idempotent.
- Recovery must commit proposal reconciliation, lock deletion and `patch_lock.recovered` audit event in one transaction; injected audit failure must preserve both the original lock and proposal state.
- A concurrent recovery that loses the conditional lock-delete race must return conflict and must not emit a success audit event.
- Permission scope matching must enforce path-component boundaries: `src` covers `src/main.rs` but not `src-private/main.rs`; nested scopes must not match sibling prefixes.
- Original hash releases lock without changing file; proposed hash reconciles applied state.
- Diverged, unreadable, missing, symlink-escape, disconnected-project states refuse unsafe recovery.
- Concurrent recovery attempts and lock deletion race.
- Verify recovery event audit trail and atomic file/DB reconciliation.

### Verification status
- Recovery inspection and explicit reconciliation endpoints committed directly to master with `[skip ci]`.
- Runtime filesystem fault-injection and SQLite concurrency tests remain mandatory; no tests were executed here.


## Symbol resolution and experience-guided planning (2026-11-19)

- Symbol graph resolution now prefers exact qualified names, then collects all namespace suffix matches, and only then falls back to short-name matches.
- Ambiguous short-name references are preserved as multiple candidate edges and counted separately; the resolver no longer selects an arbitrary HashMap entry.
- Added tests for exact qualified lookup, namespace suffixes, crate prefixes, and ambiguous short names.
- Plan creation now retrieves up to five matching project memories from the 500 most recently updated records and includes them as `relevant_experience`.
- Generated plan tasks now have default priority 3 and a sequential `depends_on` chain, enabling the task-ready endpoint to respect plan ordering.
- Experience matching remains lexical token frequency, not semantic retrieval. Import aliases are not resolved unless the extractor emits a canonical target.

### Required tests
- Exact and suffix resolution where multiple namespaces share a symbol name.
- Glob imports, aliases, re-exports, nested modules, Rust `self/super/crate`, C++ namespace aliases, Python import aliases.
- Confirm ambiguous references never silently collapse to one candidate.
- Plan memory ranking with empty memory, irrelevant memory, ties, Unicode, and malformed JSON.
- Sequential task dependency readiness and failed/blocked predecessor behavior.



## Task failure and retry lifecycle (2026-11-19)

- Added explicit `failed` task status.
- An in-progress task may transition to failed; a failed task may be retried by transitioning back to in-progress or cancelled.
- Failed tasks do not satisfy dependency gates; dependent tasks remain unavailable from the ready-task endpoint until dependencies reach completed or verified.
- Existing terminal completed/cancelled states remain terminal.

### Required tests
- planned -> in_progress -> failed -> in_progress -> implemented lifecycle.
- failed -> cancelled and invalid failed -> completed transition.
- A task depending on a failed task is not returned as ready.
- A retry does not silently reset verification evidence or dependencies.


## Workspace Evaluation Harness API (2026-11-19)

- Added `POST /api/evaluation/workspace/score` for bounded source fixtures.
- Request contains a dataset name and 1-100 unique cases with path, source, expected symbols, and expected dependencies.
- Each case is processed by the existing semantic analyzer; report includes parse status, symbol precision/recall/F1, dependency precision/recall/F1, thresholds, and per-case counts.
- TypeScript/TSX and JavaScript/JSX fixtures must verify exported interfaces/functions, classes/methods, type aliases/enums, module imports, call edges, and JSX component references.
- Relative TypeScript/JavaScript imports must resolve `./` and `../` paths, extensionless `.ts/.tsx/.js/.jsx` modules, `index.*` entry points, and NodeNext `.js` specifiers targeting `.ts/.tsx` sources without misclassifying Python relative imports.
- Input is bounded to 1 MiB per source and 10 MiB total. This endpoint does not read project files or execute build commands.
- JSON report version is 1. The fixed pass thresholds are 0.75 precision and recall for both symbol and dependency extraction, with zero parse failures.

### Required evaluation tests
- Perfect, partial, zero-match, empty expected sets, and duplicate IDs.
- Unsupported language and malformed source behavior.
- Source and dataset size boundaries, 100-case cap, duplicate IDs.
- Dependency extraction false positives and false negatives.
- Stable JSON schema and report version across revisions.
- Regression dataset snapshots and baseline comparison.



## Consolidated implementation handoff (2026-11-19)

Implemented directly on `master` in the follow-up batch:

- Dependency-aware task scheduling, ready-task listing, priority metadata, cycle rejection, and failed/retry lifecycle.
- Project memory retrieval during plan creation; generated plan steps are linked sequentially.
- Symbol resolver now prefers exact qualified matches and reports ambiguity rather than selecting a nondeterministic namespace match.
- Patch lock expiry is no longer automatic. Read-only recovery inspection and explicit stale-lock recovery require process-stopped confirmation and stored content-hash verification.
- Workspace semantic evaluation JSON API accepts bounded fixtures and reports precision/recall/F1 plus per-case parse results.
- Existing explicit user approval remains required before patch application.

### Verification not performed

No CI pipeline was started, as requested. The GitLab connector provides repository operations but no interactive Rust build/test execution in this session. The following remain mandatory in the backend environment:

```powershell
cd backend
cargo fmt --check
cargo check
cargo test
cargo build --release
```

Then run HTTP integration tests for task scheduling, memory-assisted plan creation, workspace evaluation, and patch recovery with filesystem fault injection. Do not treat this implementation batch as compile-verified until those commands pass.


## Multi-file patch batch integration coverage

- Create a 1-file and multi-file batch and verify stable ordering and task association.
- Reject duplicate, traversal, absolute, missing, symlink-escape and oversized paths/content.
- Verify transaction rollback when any file cannot be read or any proposal cannot be persisted.
- Batch approval must be all-or-none and reject stale/non-proposed members.
- Apply must reject unapproved batches and stale file hashes before modifying any file.
- Inject failure on the second write and verify first-file restoration only when its proposed hash still matches.
- Inject database status-update failure after writes and verify hash-guarded restoration.
- Verify concurrent apply attempts cannot acquire the same proposal locks.
- Verify batch status and every member proposal status remain consistent.
- Verify no shell/build/test process is executed by proposal, approval or apply endpoints.
- No formatter, compiler, unit test or filesystem fault-injection test was run for this implementation.

 
## Cognitive profile and experience memory coverage

- Profile default response, upsert, Unicode, object-only validation and 8 KiB section boundary.
- Experience creation with optional fields, tags, confidence boundaries and field-size limits.
- Experience list category/query filtering and bounded result count.
- Chat context injection is bounded to 10,000 characters and only includes user-authored profile data.
- Empty profile must not inject content.
- Explicit current user instructions take precedence over stored profile preferences.
- No automatic inference, verification, or profile mutation occurs during chat.
- No formatter, compiler, unit test or HTTP integration test was run for this implementation.


## Permission and append-only audit coverage

- No grant means patch apply and rollback return 403.
- Wrong project, wrong capability, expired, revoked, consumed one-time and wrong resource-scope grants are rejected.
- Reusable grants remain usable until expiry/revocation; one-time grants can be consumed once under concurrent requests.
- Grant create/revoke/consume events are written atomically with grant state.
- Audit UPDATE and DELETE are rejected by database triggers.
- Verify per-project previous-hash chain continuity and event hash recomputation.
- Audit persistence failure must prevent grant mutation or one-time consumption. Agent Run start, resume, cancellation, finalization and verification attachment events are written to the same project audit chain; failed audit writes must roll back the corresponding state transition.
- Confirm process.execute grants are issued only after explicit risk acknowledgement, are one-time/project-scoped in the UI, and expose only the allowlisted Compiler Check endpoint.
- Verify workspace.read and system-scoped knowledge.acquire are not accidentally treated as workspace.write; project grant APIs must reject knowledge.acquire while system grant APIs accept only knowledge.acquire.
- No formatter, compiler, concurrency test or runtime security test was run for this implementation.


## Cognitive and domain routing checks

- Verify experience memory contributes at most three lexical matches, preserves Unicode terms, and never mutates profile/experience records during chat.
- Verify no experience match is injected for unrelated questions.
- Verify domain routing for AD/Entra/Kerberos, TCP/DNS/TLS, security engineering, RAG, Windows, C++/Rust, Blender, Bevy/Unreal and shader queries.
- No compiler, formatter or runtime integration test was run for these changes.


## Security enforcement and audit verification checks

- Verify workspace.read is denied without a grant and allowed with a valid project grant for file read, scan, semantic/symbol graph, impact, dependencies and call graph.
- Verify expired, revoked, consumed one-time and path-scoped grants are rejected.
- Verify patch proposal/approval/rejection events extend the audit chain.
- Verify audit-chain validation succeeds for an intact chain and reports the first tampered event.
- Verify workspace.write is required for apply and rollback operations.
- No compiler, formatter or runtime integration test was run for these changes.


## Frontend Intelligence Core checks

- Load and save all four Cognitive Profile JSON sections.
- Reject invalid JSON and non-object profile sections with a visible error.
- Create and list experience records, including Korean text and tags.
- Browse all domain packs and display focus, source policy and evaluation criteria.
- Issue, list and revoke workspace.read/workspace.write grants for a selected project.
- Verify audit chain from the UI and display valid/invalid state.
- No frontend build or browser test was run for this implementation.


## Patch Batch UI and security checks

- Patch Batch proposal creation requires workspace.read; applying and rollback require workspace.write.
- Verify creation is atomic for 1 and 20 files, rejects 0/21 files, duplicate paths, traversal paths, oversized files and oversized aggregate payloads.
- Verify every original SHA-256 is checked before the first write.
- Verify batch approval is explicit and cannot be repeated after state transition.
- Verify batch proposal and approval events appear in audit history and the audit verifier validates the chain.
- Verify failed DB state commit triggers guarded file restoration and refuses to overwrite externally changed files.
- No compiler, formatter or runtime integration test was run for this change.


## Workspace access and Knowledge-gap UI checks

- Verify project manifest and project memory search are denied without workspace.read.
- Verify snapshot list/create/verify require workspace.read and restore requires workspace.write.
- Verify scan diff requires workspace.read.
- Ask a chat question with insufficient local retrieval and verify returned gap candidates appear in the Knowledge workspace with the original research request ID, enabling explicit candidate acquisition.
- Verify no source is automatically downloaded or admitted from a chat-time gap search.
- No compiler, formatter, frontend build or runtime test was run for this change.


## Capability allowlist and outcome audit checks

- Project grant creation accepts workspace.read/workspace.write; process.execute requires `code_execution_acknowledged=true`; knowledge.acquire is intentionally rejected by the project grant API and is managed only through the system-scoped grant API. The UI and backend must force process.execute to a one-time project-scope grant with a maximum 1-hour TTL.
- The backend rejects process.execute grants without acknowledgement, with a path scope, without one-time use, or with a TTL above one hour; a valid grant is consumed atomically when Compiler Check starts.
- Compiler Check also rejects pre-existing/manual process.execute grants that are reusable, lack an expiry, or exceed a one-hour lifetime; a newly issued valid one-time grant is consumed atomically at start.
- Successful single Patch and Patch Batch apply/rollback append corresponding outcome audit events.
- Patch proposal approval and Patch Batch approval commit their state transitions and audit-chain event in the same SQLite transaction; force an audit insert failure and verify the proposal/batch and all child proposal states remain unchanged.
- Patch proposal rejection requires a valid `workspace.write` grant scoped to the target file path. Verify missing, expired, revoked, consumed, and out-of-scope grants cannot mutate proposal, batch, Agent Run, or Experience Memory state.
- Patch proposal rejection commits the proposal/batch/Agent Run transitions, rejection Experience Memory records, and audit-chain event atomically; force an audit or experience insert failure and verify every mutation rolls back.
- Confirm audit_recorded=false is surfaced if the separate outcome-audit append fails after the filesystem/database operation succeeded.


## Domain routing evaluation checks

- Run GET /api/domains/evaluation and verify all 11 known routing cases.
- Confirm the UI labels the result as deterministic router smoke evaluation, not LLM quality evaluation.
- Add regression cases when domain keywords or routing precedence change.
- No runtime or frontend build was run for this implementation.


## Patch Batch persistence UI checks

- List recent batches and reopen a selected batch by ID.
- Confirm proposed/approved/applied status remains visible after leaving and reopening the project workspace.
- Confirm listing and detail retrieval are denied without workspace.read.


## Explicit Patch Batch rollback checks

- Apply a multi-file batch, then roll it back and verify every file matches its original content/hash.
- Modify one file externally after apply and verify the entire rollback is refused before the first restore.
- Force a rollback write or DB-state failure and verify hash-guarded compensation restores proposed content where safe.
- Verify a batch cannot be rolled back twice and that the rollback marker is included in batch list/detail responses.
- Verify rollback requires workspace.write and emits a patch_batch.rolled_back audit event.
- No compiler, formatter or runtime test was run for this implementation.


## Single-file patch authoring checks

- Load a UTF-8 file up to 1 MiB and verify its contents populate the editor.
- Reject path traversal, missing files, binary/non-UTF-8 files and files larger than 1 MiB.
- Create a single-file proposal and verify the preview contains expected/proposed SHA-256 values and a unified diff.


## Cognitive confidence checks

- Verify confidence 0.0 and 1.0 are accepted, values outside the range and non-finite values are rejected.
- Verify confidence affects ranking among otherwise matching experience records and is preserved in prompt context.
- Verify low-confidence examples remain explicitly labeled as contextual examples.


## Project metadata permission checks

- Verify task/change/memory reads are denied without workspace.read.
- Verify task creation, task updates, scheduling, planning, project connect/update/delete require workspace.write.
- Verify project creation remains available to the local operator before a project-scoped grant exists.


## Multi-domain routing checks

- Verify mixed Rust/Vulkan/GPU pipeline questions include C++/Rust, Shader Engineering and Graphics/Rendering packs.
- Verify no more than three packs are injected to bound prompt overhead.
- Verify generic non-technical questions receive no domain pack.


## Identity and starter profile checks

- Verify identity routing includes Quest RMAD/FRC/Identity Defense/Change Auditor guidance.
- Verify starter profile values are only persisted after explicit Save and can be fully edited before saving.
- Verify resource scope validation rejects absolute paths, drive-qualified paths, empty/dot/dot-dot segments and backslash separators.


## Project task and planning UI checks

- Create a task and verify it appears in the project task list.
- Generate a plan and verify sequential dependency metadata is stored.
- Verify invalid task state transitions are rejected.
- Verify the verified transition requires user-supplied verification evidence.
- Change task priority and verify scheduling metadata persists.
- Link a Patch Batch to a task and verify task_id appears in batch detail.


## Task and memory audit checks

- Verify task creation, status transitions and scheduling commit their state changes and audit-chain events in one SQLite transaction; inject audit insert failures and assert the task row/details remain unchanged.
- Verify Patch Proposal and Patch Batch creation require `workspace.write` (file-scoped for a single proposal, project-scoped for a batch) and that proposal/batch rows and audit events commit or roll back together.
- Verify Patch Batch rollback writes the rollback marker, proposal states and audit event in one database transaction; inject audit failure after filesystem restoration and assert the database rolls back and the filesystem compensation restores the applied bytes.
- Verify Agent Run cancellation, resume and verification attachment require `workspace.write`; read-only grants must not mutate run state, and valid write grants must preserve their existing atomic audit behavior.
- For every atomic mutation above, assert successful responses report `audit_recorded: true`; audit failure must return an error and must never report a successful unaudited mutation.


## Patch Batch hardening regression tests (2026-11-20)

Regression coverage committed to `master`:

- Path traversal: existing Rust path validation tests cover parent traversal, absolute paths, drive-qualified paths, backslashes, and non-normalized segments.
- Symlink escape: `project_patch_rejects_windows_symlink_escape` creates a Windows directory symlink to an external target and verifies canonical-path containment rejects it without modifying the external target; the test reports an explicit skip only when the host account lacks symlink privilege.
- Stale hash: `stale_hash_is_rejected_before_patch_bytes_are_produced` verifies an externally changed file cannot pass the approved patch hash check.
- All-or-none apply preflight: `batch_apply_preflight_is_all_or_none_when_later_file_is_stale` verifies every member's current/original/proposed hashes are checked as a set before the apply handler begins its first write.
- Rollback hash validation: `batch_rollback_refuses_changed_file_or_tampered_stored_hashes` verifies changed file bytes and tampered stored content hashes are rejected.
- Lock contention: `patch_lock_contention_allows_exactly_one_owner` concurrently attempts to acquire the same database-backed patch lock and expects exactly one winner.
- HTTP response contract: `patch_batch_http_contract_preserves_frontend_field_names_through_lifecycle` exercises the actual Axum handlers through HTTP requests for create, list, detail, approve, apply, rollback, task list, and the fields consumed by the frontend (`batches`, `items`, `batch_id`, `status`, `rollback_status`, `audit_recorded`, `file_count`, `allowed_transitions`).

**Execution status: NOT RUN / NOT VERIFIED in this implementation session.** The GitLab repository connector can update and inspect source files but does not execute the Rust toolchain or frontend build. The HTTP lifecycle test is included in the Windows validation suite. Run `./test.ps1` from the repository root and review the Rust, database integration, and frontend build results before treating this work as verified.

### Follow-up implementation notes (2026-11-20)

- Patch previews now use a line-based Myers diff and emit separate unified-diff hunks with three context lines. A bounded diagonal-work budget falls back to a coarse prefix/suffix hunk to avoid unbounded diff computation.
- Patch path validation explicitly rejects POSIX-rooted paths independent of the host platform, in addition to traversal and drive-qualified paths; Windows reparse-point/symlink containment is covered by the Windows-only regression test.
- Agent DB initialization now creates the hash-chain audit table and rejects audit UPDATE/DELETE operations with SQLite triggers. The audit table is intentionally not cascaded away when a project row is deleted.
- `test.ps1` runs the complete Windows Rust test suite, including the HTTP lifecycle contract test that provisions its own disposable databases.

## Agent Coding Loop validation cases

The following cases are required for the supervised project-coding path. They are written as executable acceptance scenarios; GitLab CI uses the Windows shell runner; local runtime verification remains required.

- Semantic context ranks indexed paths, qualified symbols and dependency targets with BM25, optionally adds vector similarity through the configured embedding provider, fuses ranks with RRF, falls back to BM25 after a 3-second embedding timeout, and caps injected source evidence at 48 KiB.
- When a file hash differs from the latest workspace scan, the current file is re-analyzed in memory; stale indexed symbols must not be presented as current source facts.
- A semantic scan from a previous project root must not be reused after the registered root changes.
- Symbol search returns bounded top-K definitions with language, path, qualified name and kind; symbol impact bounds returned definitions/references, and both report scan/result truncation and explicit static-analysis limitations. Each scan reads at most 2,048 records of at most 32 KiB of UTF-8 payload each.
- Architecture inspection reports scan quality, language distribution, symbol/dependency counts and top-level directories without reading credential files.
- First-round inspect/search results are sent to a bounded follow-up completion; the model may request one additional action round, after which a final synthesis is required.
- File inspection returns 8 KiB UTF-8 chunks from files up to 1 MiB with a full-file SHA-256, byte offsets and EOF metadata; the follow-up context includes at most 16 KiB of source content and marks omitted chunks explicitly.
- The total action budget is 12, and an additional action envelope emitted during final synthesis is stripped and reported as deferred.
- Agent Patch Batch creation uses a stable `(run_id, round, action_index)` idempotency key and rejects reuse with a different canonical payload hash; a concurrent retry returns the original Patch Batch rather than creating a duplicate.
- A repair attempt must not create a new Patch Batch when every proposed file repeats the same path, expected SHA-256 and proposed SHA-256 from a previously rejected batch in the same Agent Run; materially changed file content remains eligible. Rejection also creates a bounded project-scoped Experience Memory record linked to the Agent Run, with the affected file paths and an instruction to avoid identical content.
- A patch proposal must include the SHA-256 returned by current file inspection; the Patch Batch API rechecks it before creating the proposal. For partial or large-file context, exact text edits require each expected_text to occur exactly once and are applied to the current UTF-8 source before the review diff is generated. The batch remains unapplied until the existing approval flow is used.
- Symlinked targets resolving to .env, .git metadata, .ssh, .aws, .terraform state, service-account credentials, .npmrc, .netrc, private keys, certificates or other credential paths are rejected for inspection, context injection and patch proposal.
- Each completed action is checkpointed with round/index, typed action and result; a stale running Agent Run is marked failed after 15 minutes while preserving completed checkpoints and without replaying actions.
- A failed Agent Run with a stored request context can be resumed explicitly; completed checkpoints are skipped, uncheckpointed Patch Batch actions reuse the same idempotency key, and concurrent resume requests cannot both claim the run. Resumable storage strips unrelated request fields and bounds conversation history to 96 KiB/30 messages; large original requests remain resumable when the required system and latest user messages fit the bound.
- Stale Agent Run recovery marks the run failed and appends `agent_run.stale_recovered` in the same SQLite transaction; an audit insert failure must roll back the status transition and preserve checkpoints.
- A running Agent Run accepts one durable cancellation request; action loops and follow-up stages observe it before dispatching additional work, the in-flight action may finish and checkpoint, and the cancelled run cannot be resumed. Cancellation, resume, Patch Batch lifecycle and run-detail lookups must reject or return empty results when the project ID does not own the run. Finalization and cancellation must serialize: if cancellation commits before finalization, the run is terminally cancelled and non-resumable. The current `agent_runs.status` constraint represents this as `status='failed'` plus a non-null `cancel_requested_at_unix`; API/UI consumers must use the cancellation marker and cancellation result, not infer an ordinary failure from the status column alone. If finalization commits first, the cancellation request is rejected. Repair reasoning is claimed exactly once in durable database state across repeated resumes; even after the action budget is exhausted, the repair model may summarize but cannot dispatch additional actions.
- The single-use repair claim and `agent_run.repair_claimed` audit event commit atomically; audit failure must leave `repair_attempted=0` so no unrecorded claim is consumed.
- Cancellation while a model follow-up HTTP request is pending drops the in-flight request within the bounded cancellation polling interval; no later action round is dispatched.
- Compiler Check results cannot be attached while a Patch Batch is still awaiting approval; attached checks must start strictly after the latest Agent Run/Patch Batch state update (same-second timestamps are ambiguous and rejected) so pre-apply checks cannot be reused as post-apply evidence. Repair eligibility must use the strict pass predicate (`status=succeeded`, `exit_code=0`, no timeout, complete output), not the status label alone.
- A Compiler Check ID can be associated with at most one Agent Run; concurrent or subsequent attempts to reuse it for another run must return a conflict, and the link must roll back if verification attachment/audit persistence fails.
- Database startup backfills existing `controlled_verification` records into the unique check-to-run link table before enforcing single-use attachment; repeated initialization is idempotent.
- Verify a compiler parent that exits while a spawned descendant retains inherited stdout/stderr handles cannot block output-reader joins; Windows Job Object cleanup must terminate the orphaned descendant.
- Project reconnect and deletion must return a conflict while Compiler Check owns that same project's lifecycle permit; unrelated projects remain independently mutable, and a check cannot start while its project's root is being changed or deleted.
- Action failures and final synthesis failures remain visible in the Agent Run result history; no test is marked verified by the model. A recovered action updates its deterministic Experience Memory record rather than leaving a stale failed outcome as the latest learned result.

Recommended local validation commands after pulling master (PowerShell):

    .\Check-Backend.ps1
    cargo test --manifest-path backend/Cargo.toml agent_execution
    cargo test --manifest-path backend/Cargo.toml semantic_analysis
    cargo test workspace_scanner
    cargo test patch_engine
    cargo check --locked

Frontend validation remains separate:

    cd frontend
    npm run lint
    npm run build


## System capability audit chain checks

- Verify system grant creation, use, and revocation append a single matching event in the same transaction as the corresponding permission change.
- Verify the system audit hash chain binds event ID, grant ID, event type, actor, predecessor hash, timestamp, and details JSON.
- Verify updates and deletes against `system_permission_audit` fail because of append-only SQLite triggers.
- Verify `GET /api/system/permission-audit/verify` detects modified event content, changed actors, reordered rows, removed rows, and broken predecessor links.
- Verify the additive migration chains pre-existing system audit rows in rowid order without deleting grants or events.
