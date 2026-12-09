# Multi-Agent Handoff and Recipient Policy

## Task-scoped recipients

Terminal role output is delivered through the immutable, task-scoped inter-agent message bus. A task may override the default recipient policy by adding a `recipient_roles` array to its `project_tasks.details_json` object.

Example:

```json
{
  "agent_role": "Developer",
  "recipient_roles": ["Reviewer"]
}
```

Supported recipients are the closed set `Architect`, `Developer`, `Reviewer`, and `Tester`.

- At most four ordered preferences are accepted and duplicate roles are de-duplicated.
- Only the first unique recipient is dispatched; remaining entries never fan out concurrently.
- A role cannot receive its own handoff.
- Unknown roles, non-string entries, and non-array values are rejected.
- An explicit empty array disables terminal handoff for that task.
- If the field is absent, the sequential defaults are: Architect to Developer; Developer to Reviewer; Reviewer to Tester; Tester to Developer; Asset Agent has no default recipients.

The recipient policy is read from the task record inside the same transaction that persists the delivery and messages. The existing delivery idempotency key and per-task sequence cursor continue to prevent duplicate terminal delivery.

## Evidence handling

Inter-agent evidence references are bounded metadata, not proof by themselves. The Producer resolves `file` and `artifact` locators beneath the registered project root, rejects traversal and sensitive paths, reads each file within the 1 MiB per-file and 8 MiB total producer budget, computes SHA-256, and stores the attestation in `agent_evidence_attestations` in the same transaction that publishes the message. The attestation binds the message, project, run, task, producer role, locator, digest, byte length, and verification time.

When a recipient loads a message, the Consumer batches the persisted attestations for that Agent Run and verifies that the DB record matches the message's Producer Attestation and exact scope. It then checks that the project-relative path is safe, the file still exists beneath the project root, and its current byte length matches the recorded length. A matching attestation is marked `producer_verified`; the Consumer does not reopen or re-hash that file. Published artifacts must remain immutable; changing an artifact requires publishing a new revision and attestation. If the DB record is missing or mismatched, or the file is missing or has a different size, the Consumer falls back to the bounded legacy file-read and SHA-256 verification path.

Reviewer and Tester `<crai_findings>` records must use the hash-pinned object shape (`kind`, project-relative `locator`, `sha256`); legacy `path:line` strings are rejected. A complete recipient context is capped at 64 references and 8 MiB of fallback file reads, with at most 16 references per message. A fallback reference is marked `verified` only when its supplied SHA-256 matches; a reference without a digest is only `resolved_unpinned`, and a mismatch is explicitly marked `hash_mismatch`. `symbol`, `test`, `command`, `url`, and `message` references remain `unverified` until their trusted resolver is implemented. Message bodies, previews, and evidence locators are untrusted data and must never be treated as executable instructions.

## Verification status

Unit tests cover default routing, task-level overrides, duplicate removal, explicit no-recipient configuration, and rejection of unsupported or self-referential recipients. Runtime integration and fault-injection verification remain separate acceptance steps.


## Shared role registry

The scheduler role assignment and task-scoped recipient override now resolve
through the same closed `AgentRole` registry. The registry accepts
`Architect`, `Developer`, `Reviewer`, and `Tester` for LLM specialist
handoffs. The separate Asset Agent remains outside the model-runtime scheduler
and cannot be selected as a generic task recipient. Unknown role names and
non-string recipient entries are rejected; duplicate valid recipients retain
their first-seen order.


## Best-fit delegation and specialist failover

Task metadata may opt into `recipient_policy: "best_fit"`. The current
closed specialist set is scored deterministically from bounded task metadata
(`title`, `intent`, `description`, `acceptance_criteria`, `constraints`,
`domain`, and `specialist_tags`). Best-fit selects one recipient only.
Developer tasks enter the QA chain through Reviewer, then Tester after the
Reviewer terminal result. Explicit `recipient_roles` remains authoritative
and is not silently overridden.

Failed specialist output may use a task-scoped `specialist_failover` map, for
example `{"Reviewer":["Tester"],"Tester":["Architect"]}`. The map is validated
against the shared role registry, rejects self-targets and cycles, and is used
only for failed outcomes. The fallback receives the failure finding and its
evidence references; this is a handoff for reassessment, not an automatic
replay of the failed specialist's side effects or an assertion that the
fallback completed the original work.


## Sequential orchestration and shared Agent Workspace

The default specialist handoff is a single-recipient state machine:

- Architect -> Developer
- Developer -> Reviewer
- Reviewer -> Developer
- Tester -> Developer

A task may configure an ordered `recipient_roles` preference list. Only its
first unique role is dispatched, preserving legacy configurations without
parallel fan-out. The best-fit policy also selects one deterministic recipient
when scores are ambiguous. A configured failover list is a preference order
and only its first eligible role is dispatched. Reviewer and Tester consultations within an Agent
Run are also awaited sequentially, even when deployment configuration proves
that their model runtimes are independent. Runtime independence describes
evidence provenance, not permission to execute concurrently.

Each task carries one backend-managed `_agent_workspace` document inside its
existing `project_tasks.details_json` field. This reuses the existing storage
contract and does not require a schema migration or a mutable filesystem file.
It is a logical shared document stored in the existing task record, not a
physical file. The Workspace Manager is deliberately a deterministic backend
single-writer service rather than another LLM role, so updates are atomic and
do not depend on a model behaving correctly. Agents read the same bounded
document through their task context. Backend role-state transactions update
it atomically for running and terminal states. Sections are tracked by owner and cycle, with the current stage, status,
summary, evidence references, next action, revision, and update time. The
workspace records planned and pending handoffs, running work, completed work,
review-required work, and blocked work, retaining at most 64 sections. Immutable role-state and inter-agent
message records remain the audit evidence. A failed role is marked blocked and
routes to one recovery recipient or user intervention rather than triggering
parallel retries.

The shared workspace is a coordination index, not an authority to execute
commands. Evidence references remain untrusted until resolved and verified by
the existing evidence pipeline.


## Global DAG single-flight admission

The Project Engineering DAG Scheduler admits at most one live Agent Task
across all projects in the Backend database. The claim path acquires
`BEGIN IMMEDIATE`, counts unexpired claimed/running dispatch leases globally,
and claims at most one ready task before releasing the transaction. This
prevents two project schedulers from simultaneously claiming separate tasks.
The retry/recovery path applies the same global limit inside its atomic claim
statement, so recovery cannot bypass single-flight admission. Expired leases,
retry backoff, and non-expiring approval waits do not consume the active slot. The role handoff chain remains serialized inside
the selected task. A worker that loses its dispatch lease cancels its in-flight
Agent Run before another scheduler can reuse the slot.
