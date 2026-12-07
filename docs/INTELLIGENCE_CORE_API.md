# CRAI Intelligence Core API

This document describes the current implementation contract for the six engineering capability areas. It records implemented API surfaces and their current trust boundaries; it does not imply that a build or runtime verification has passed.

## Cognitive Core

| Method | Endpoint | Purpose |
|---|---|---|
| GET | `/api/cognitive/profile` | Read the user-authored Personality, Philosophy, Communication and Boundaries profile |
| PUT | `/api/cognitive/profile` | Replace the four profile sections; each must be a JSON object up to 8 KiB |
| GET | `/api/cognitive/experiences?limit=100` | List recorded experiences |
| GET | `/api/cognitive/memory/export?limit=25&after_created_at=...&after_id=...` | Export source experiences, profile and bounded lifecycle/deletion audit (control-token protected; page size 1-50, default 25; includes explicit truncation flags for lifecycle/evidence and deletion audit) |
| POST | `/api/cognitive/experiences` | Record situation, decision, rationale, outcome, tags and confidence |

Chat context includes the saved profile and up to three lexically relevant experience examples. Confidence affects ranking, but examples are explicitly treated as contextual evidence rather than universal rules. No personality inference or automatic profile mutation is performed.

## Code Intelligence and Engineering Agent

All project endpoints below use the project ID in the route.

| Method | Endpoint | Capability |
|---|---|---|
| GET | `/api/projects/{id}/file?path=...` | `workspace.read` |
| POST | `/api/projects/{id}/scan` | `workspace.read` |
| GET | `/api/projects/{id}/manifest` | `workspace.read` |
| GET | `/api/projects/{id}/semantic` | `workspace.read` |
| GET | `/api/projects/{id}/symbol-graph` | `workspace.read` |
| GET | `/api/projects/{id}/call-graph` | `workspace.read` |
| GET | `/api/projects/{id}/dependencies` | `workspace.read` |
| GET | `/api/projects/{id}/impact?symbol=...` | `workspace.read` |
| GET | `/api/projects/{id}/diff?from=...&to=...` | `workspace.read` |
| GET/POST | `/api/projects/{id}/tasks` | Read / `workspace.write` |
| PUT | `/api/projects/{project_id}/tasks/{task_id}` | `workspace.write` |
| PUT | `/api/projects/{project_id}/tasks/{task_id}/schedule` | `workspace.write` |
| POST | `/api/projects/{id}/plan` | `workspace.read` + `workspace.write` |
| GET/POST | `/api/projects/{id}/patch-batches` | Read / `workspace.read` |
| GET | `/api/projects/{id}/patch-batches/{batch_id}` | `workspace.read` |
| POST | `/api/projects/{id}/patch-batches/{batch_id}/approve` | Explicit approval |
| POST | `/api/projects/{id}/patch-batches/{batch_id}/apply` | `workspace.write` |
| POST | `/api/projects/{id}/patch-batches/{batch_id}/rollback` | `workspace.write` |

Patch Batch accepts 1-20 project-relative files and at most 5 MiB total proposed content. Each file has a stored original/proposed SHA-256 and unified diff. Apply checks every original and stored content hash before the first write. Rollback checks every applied hash before restoring any file and uses guarded compensation if a later operation fails.

Project task state `verified` requires user-supplied verification evidence. CRAI does not execute tests or commands to mark a task verified.

## Knowledge Intelligence

Chat responses may include a `crai_knowledge_gap` field when local retrieval returns fewer than two chunks or the independent Knowledge Reviewer marks a factual claim, including an uncited claim, as `insufficient_evidence` or `unverifiable`. The Reviewer classifies non-factual prose separately so greetings and transitions do not become false factual failures. In the latter case CRAI persists a research request containing the original question and missing claim descriptions, then searches the configured provider when autonomous search is enabled. The frontend surfaces the request and candidates so the user can review and explicitly acquire selected sources. Candidate discovery does not automatically download or admit a source.

Candidate discovery does not automatically download or admit a source. Source acquisition, refresh, extraction, structuring, and evidence mutations require an active system-scoped `knowledge.acquire` grant. The grant is issued through `POST /api/system/permission-grants` and is separate from project workspace grants.

## Security & Agent Control

| Method | Endpoint | Purpose |
|---|---|---|
| GET/POST | `/api/projects/{id}/permission-grants` | List/create project grants |
| DELETE | `/api/projects/{id}/permission-grants/{grant_id}` | Revoke a grant |
| GET | `/api/projects/{id}/execution-audit` | `workspace.read` + read audit events |
| GET | `/api/projects/{id}/execution-audit/verify` | `workspace.read` + recompute and verify the SHA-256 event chain |

`workspace.read`, `workspace.write`, and `process.execute` can currently be granted. Grants default to project scope, can be narrowed to a normalized relative path prefix where supported, expire between 60 seconds and 30 days, and may be one-time. No grant is issued by default.

`process.execute` is restricted to the dedicated Compiler Check endpoint. It is project-scoped, always one-time, expires within 60 seconds to one hour, and requires explicit acknowledgement of the execution risk. The only exposed process operation is `cargo check --locked --message-format=json`; no shell or arbitrary command endpoint exists. Cargo can still execute project `build.rs`, proc-macros, and Cargo-configured build tools under the backend service account, so this is an allowlisted operation, not a sandbox. Do not expose the backend beyond a trusted local/private boundary until authentication and stronger process isolation are implemented.

**Grant administration authentication:** GET/POST/DELETE permission-grant endpoints and execution-audit read/verify endpoints require the `x-crai-control-token` header. Configure `CRAI_CONTROL_TOKEN` as a 32-256 character secret in the Backend environment. The token is compared without early-exit byte comparison and is never returned by an API. The Intelligence Workspace accepts it into the current browser session only; clearing the session removes it. If the environment variable is missing or too short, grant administration fails closed with HTTP 503; a missing or incorrect token returns HTTP 401. CORS explicitly allows this header only for the configured local UI origins. This is a shared single-operator control secret, **not** per-user identity, SSO, or role-based multi-user authentication. Reverse proxies must still enforce TLS and their own authenticated access policy.

**Trust boundary:** the control token authenticates possession of the single-operator administrative secret, but does not bind actions to a human identity. The Backend should remain on loopback or behind an authenticated private reverse proxy. The audit chain is tamper-evident for modifications that do not recompute the entire chain; it is not immutable against an administrator with direct SQLite file access.

## Supervised Agent Runs

Project Chat can create a persisted Agent Run with typed actions, bounded request context, per-action checkpoints, round plans, tool feedback and final outcome. The following endpoints require the project's workspace.read grant:

| Method | Endpoint | Purpose |
|---|---|---|
| GET | /api/projects/{id}/agent-runs | List project-scoped Agent Run history and checkpoint counts |
| GET | /api/projects/{project_id}/agent-runs/{run_id} | Read one run, action results, checkpoints and linked Patch Batch states |
| POST | /api/projects/{project_id}/agent-runs/{run_id}/resume | Explicitly resume a failed run from durable checkpoints |
| POST | /api/projects/{project_id}/agent-runs/{run_id}/cancel | Request cooperative cancellation of a running Agent Run |
| POST | /api/projects/{project_id}/agent-runs/{run_id}/verification | Attach a project Compiler Check result to the run |

Resume stores only the generation settings required for follow-up and a sanitized conversation history bounded to 96 KiB and 30 messages. A failed run without a resumable context cannot be resumed. Completed checkpoints are not replayed; uncheckpointed Patch Batch actions reuse their per-run action key. A run permits one persisted repair follow-up. Exact repeated file fingerprints from rejected Patch Batches in the same run are rejected.

Cancellation is cooperative: action loops and follow-up stages check the persisted request before dispatching more work. An already in-flight model request or action may finish and checkpoint. The finalization transaction serializes against cancellation, preserves completed checkpoints, and records the cancellation event. A cancelled run cannot be resumed, although separately user-approved Patch Batch operations remain governed by their own lifecycle.

Compiler Check attachment is rejected while any linked Patch Batch is awaiting approval. The check must start strictly after the latest Agent Run/Patch Batch update; same-second timestamps are treated as ambiguous. Passing requires a succeeded status, zero exit code, no timeout and complete output. Attaching a check never marks a Task verified.

Agent Run start, resume, cancellation, finalization and verification attachment are appended to the project's SHA-256 audit chain in the same transaction as their state changes.

## Domain Intelligence

| Method | Endpoint | Purpose |
|---|---|---|
| GET | `/api/domains` | List domain packs |
| GET | `/api/domains/{id}` | Read a domain pack |
| GET | `/api/domains/evaluation` | Run deterministic keyword-router smoke cases |

The router can inject up to three relevant domain packs for mixed technical questions. The routing smoke suite evaluates keyword-to-pack selection only; it does not measure LLM answer quality or specialist competence.

## Frontend entry points

- **Projects:** project task planning, code intelligence inspection, single/multi-file patch proposal, approval, apply and rollback.
- **Intelligence Core:** Cognitive Profile, Experience Memory, Domain Packs, permission grants and audit verification.
- **Knowledge:** review source candidates surfaced by chat-time gap detection and explicitly acquire selected sources.

## Current non-goals and limitations

- No shell/process execution.
- No compiler-grade C++ semantic analysis or complete cross-translation-unit resolution.
- No autonomous source ingestion without user selection.
- No authenticated operator identity for permission administration.
- No production verification until the user runs the backend/frontend builds and the documented integration tests.
