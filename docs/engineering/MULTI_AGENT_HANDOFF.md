# Multi-Agent Handoff and Recipient Policy

## Task-scoped recipients

Terminal role output is delivered through the immutable, task-scoped inter-agent message bus. A task may override the default recipient policy by adding a `recipient_roles` array to its `project_tasks.details_json` object.

Example:

```json
{
  "agent_role": "Developer",
  "recipient_roles": ["Reviewer", "Tester"]
}
```

Supported recipients are the closed set `Architect`, `Developer`, `Reviewer`, and `Tester`.

- At most four entries are accepted.
- Duplicate entries are de-duplicated while preserving their first-seen order.
- A role cannot receive its own handoff.
- Unknown roles, non-string entries, and non-array values are rejected.
- An explicit empty array disables terminal handoff for that task.
- If the field is absent, the existing defaults remain: Architect to Developer; Developer to Reviewer and Tester; Reviewer or Tester to Developer; Asset Agent has no default recipients.

The recipient policy is read from the task record inside the same transaction that persists the delivery and messages. The existing delivery idempotency key and per-task sequence cursor continue to prevent duplicate terminal fan-out.

## Evidence handling

Inter-agent evidence references are bounded metadata, not proof by themselves. When a message is loaded for a recipient, the backend resolves `file` and `artifact` locators beneath the registered project root, rejects traversal and sensitive paths, bounds reads to 1 MiB, computes SHA-256, and attaches a short text preview when available. Reviewer and Tester `<crai_findings>` records must use the same hash-pinned object shape (`kind`, project-relative `locator`, `sha256`); legacy `path:line` strings are rejected. Findings are eligible for consensus only after each referenced file is resolved and its digest matches the current project file. A complete recipient context is capped at 64 references and 8 MiB of file reads, with at most 16 references per message. A reference is marked `verified` only when its supplied SHA-256 matches; a reference without a digest is only `resolved_unpinned`, and a mismatch is explicitly marked `hash_mismatch`. `symbol`, `test`, `command`, `url`, and `message` references remain `unverified` until their trusted resolver is implemented. Message bodies, previews, and evidence locators are untrusted data and must never be treated as executable instructions.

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
`domain`, and `specialist_tags`). A clearly higher Reviewer or Tester score
selects that specialist first; close or weak scores preserve the existing
Reviewer + Tester fan-out. Explicit `recipient_roles` remains authoritative
and is not silently overridden.

Failed specialist output may use a task-scoped `specialist_failover` map, for
example `{"Reviewer":["Tester"],"Tester":["Architect"]}`. The map is validated
against the shared role registry, rejects self-targets and cycles, and is used
only for failed outcomes. The fallback receives the failure finding and its
evidence references; this is a handoff for reassessment, not an automatic
replay of the failed specialist's side effects or an assertion that the
fallback completed the original work.
