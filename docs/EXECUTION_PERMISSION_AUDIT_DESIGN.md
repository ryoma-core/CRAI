# CRAI V2 Permission and Execution Audit Design

Status: Partial implementation. Project-scoped permission grants and the Agent DB SHA-256 audit chain are implemented. General-purpose process execution remains disabled; the only executable workflow is the separately acknowledged, one-time, project-scoped Compiler Check allowlist (`cargo check --locked --message-format=json`). The broader execution workflow below remains a design proposal.

## 1. Purpose and security boundary

CRAI V2 may inspect a connected project, propose edits, execute approved development commands, and report results. This design separates planning from authorization and execution. A model-generated plan is untrusted input; it is never itself permission to perform an operation.

The initial implementation must be deny-by-default. Until a capability is explicitly granted, CRAI is read-only.

## 2. Security principals and capabilities

Use a local CRAI installation identity as the policy owner. A project connection does not grant write or execution access.

Capabilities are independent and scoped:

| Capability | Allowed operation | Default |
|---|---|---|
| project.read | Read files inside an approved project root | Deny until project is connected |
| project.search | Enumerate/index files inside the root | Deny until project is connected |
| project.write | Create or modify files | Deny |
| project.delete | Delete files | Deny |
| process.execute | Run only the dedicated allowlisted Compiler Check command; no arbitrary executable or argument list | Deny by default; explicit acknowledgement, one-time use, project scope, and a maximum 1-hour TTL required |
| network.access | Access an explicitly approved network destination | Deny |
| knowledge.ingest | Add an approved source to Knowledge | Deny |

A grant must identify the project, capability, allowed root or resource, expiry, and whether one-time or reusable. Never infer write, delete, execute, or network permissions from project.read.

## 3. Path and filesystem enforcement

- Canonicalize the project root and every target path immediately before access.
- Require the resolved target to remain beneath the canonical project root.
- Reject traversal, alternate data streams where applicable, device paths, UNC paths outside the approved root, and paths that resolve through symlinks/reparse points outside the root.
- Re-check the target immediately before mutation to reduce time-of-check/time-of-use races.
- Do not follow symlinks/reparse points during recursive scans unless a future explicit policy permits them.
- Protect CRAI configuration, credentials, databases, Knowledge corpus, model files, and evaluation reports from project-scoped write/delete grants.
- Enforce file-size, total-change, and operation-count limits.

A string-prefix check is not sufficient for path containment. Use canonical path components and platform-specific handling.

## 4. Plan, preview, approval, execute

All mutations follow a four-stage state machine:

proposed -> validated -> awaiting_approval -> approved -> executing -> succeeded | failed | cancelled

1. Proposed: The agent emits a typed operation plan. No filesystem or process mutation occurs.
2. Validated: The backend validates capability, path containment, file type, limits, command allowlist, and current file state.
3. Awaiting approval: CRAI displays a human-readable diff, exact paths, exact executable and arguments, working directory, expected side effects, and rollback availability.
4. Approved: Approval is bound to the immutable plan hash, project ID, target paths, expected pre-change hashes, exact command/arguments, and a short expiry. Any plan change invalidates approval.
5. Executing: The executor revalidates the approval and preconditions, then performs only the approved operations.
6. Terminal: Record success/failure, outputs, changed-file hashes, and rollback references.

Approval must be explicit for each destructive or execution operation. No approval by silence, chat context, or inferred intent. A single approval must not authorize future unrelated actions.

## 5. Process execution policy

- Do not pass model-generated strings to a shell.
- Prefer direct process APIs with a fixed executable path and structured argument array.
- Require an executable allowlist per project or a separate approval for an executable not previously trusted.
- Bind approval to executable path/hash, argument vector, working directory, environment allowlist, timeout, and resource limits.
- Do not inherit the full user environment. Exclude credentials and unrelated secrets.
- Set a timeout, terminate the process tree on timeout/cancellation, cap stdout/stderr, and record the exit code.
- Start with build/test commands only. Arbitrary shell, PowerShell, scripts, installers, service control, and privilege elevation remain denied unless separately designed and approved.
- Network access from child processes is a separate capability; an executable approval does not imply network permission.

## 6. Execution audit

Audit events are structured, append-only records. Each event should include:

- event_id, correlation_id, timestamp, schema version
- actor (user, agent, system) and authenticated local session
- project ID and capability evaluated
- operation type and state transition
- normalized target paths and pre/post SHA-256 hashes where applicable
- plan hash and approval ID/hash
- executable identity, argument array (with secret redaction), working directory, timeout
- result, exit code, duration, bounded stdout/stderr references
- rollback artifact/reference and rollback status

Never store passwords, API keys, access tokens, private keys, or raw secret-bearing environment values in audit events. Redaction must happen before persistence, not only in the UI.

Use a monotonically increasing sequence and hash chaining (previous_event_hash, event_hash) to make accidental or unauthorized edits detectable. Hash chaining alone is not a guarantee against an attacker who can rewrite the entire store; protect the audit database/file with OS ACLs and provide export to a separately controlled destination.

Audit write failure is a hard failure for mutations: if the system cannot persist the approval/execution event, do not execute the operation. Audit reads should be available independently of the agent's conversational memory.

## 7. Rollback and recovery

- Capture pre-change content or a content-addressed backup before overwriting/deleting a file.
- Rollback is a new audited operation, not silent history rewriting.
- Never claim rollback is available unless the required backup was successfully persisted and verified.
- Do not automatically roll back arbitrary process side effects. Build/test output and filesystem changes can be rolled back only when their effects are known and captured.
- Preserve failed execution evidence and partial-change inventory.

## 8. Data model proposal

Suggested logical records (storage implementation remains an engineering decision):

- permission_grants: grant ID, project ID, capability, resource scope, expiry, one-time flag, status, created/revoked timestamps.
- execution_plans: plan ID, project ID, plan hash, typed operations, precondition hashes, state, created/expiry timestamps.
- execution_approvals: approval ID, plan ID/hash, approver, approved timestamp, expiry, consumed timestamp.
- execution_runs: run ID, plan ID, approval ID, executor identity, start/end, result, exit code.
- execution_audit_events: append-only event envelope and hash-chain fields.
- execution_artifacts: backup/output references, content hashes, retention metadata.

Do not store the only copy of a rollback artifact inside the directory being modified.

## 9. API boundary proposal

Keep policy decisions in the Rust backend, not in React UI code.

Potential endpoints (names are proposals, not existing APIs):

- GET /api/projects/{id}/permissions
- POST /api/projects/{id}/permission-grants
- DELETE /api/projects/{id}/permission-grants/{grant_id}
- POST /api/projects/{id}/execution-plans
- GET /api/execution-plans/{plan_id}
- POST /api/execution-plans/{plan_id}/approve
- POST /api/execution-plans/{plan_id}/execute
- POST /api/execution-runs/{run_id}/cancel
- GET /api/projects/{id}/execution-audit

Every mutating endpoint must enforce the same backend policy regardless of caller/UI.

## 10. Required security tests before enabling writes

- Read grant cannot write, delete, or execute.
- Project A grant cannot access Project B.
- Traversal, symlink/reparse escape, UNC/device path, and case/Unicode path edge cases are rejected.
- Changed file hash after approval invalidates the plan.
- Changed command, argument, executable, environment, or working directory invalidates approval.
- Expired, revoked, reused, or wrong-project approval is rejected.
- Audit persistence failure prevents execution.
- Secret values do not appear in audit records or reports.
- Timeout and cancellation terminate the complete child process tree.
- Partial failure records every completed mutation and exposes only verified rollback options.
- Concurrent execution cannot consume the same one-time approval twice.

## 11. Delivery order

1. Threat model and local trust boundary review.
2. Read-only project inspection with path containment tests.
3. Permission grant storage and policy evaluator, default deny.
4. Immutable execution plan and diff preview.
5. Approval binding and one-time consumption.
6. Append-only audit and hash-chain verification.
7. File write operations with verified backups and rollback.
8. Fixed executable build/test runner with process isolation and limits.
9. Adversarial security test suite.
10. Only then consider broader command execution.

Until these controls are implemented and tested, CRAI V2 project access must remain read-only.