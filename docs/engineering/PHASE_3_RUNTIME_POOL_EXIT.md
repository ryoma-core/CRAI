# Phase 3 Exit Record: Agent Runtime Pool Reliability

## Scope

This exit record closes the third implementation slice focused on multi-endpoint Agent Runtime Pool reliability. It does not claim that all CRAI domains or all production acceptance criteria are complete.

## Implemented on master

- Role-specific runtime candidate lists support persisted URL arrays and role-specific environment variables.
- Candidate probes run concurrently with a bounded timeout.
- Runtime model identity is checked independently from transport responsiveness.
- Reviewer and Tester isolation excludes the shared runtime before candidate selection.
- Per-endpoint concurrency is bounded by a Semaphore.
- Runtime probe health uses a SQLite-persisted circuit breaker: three consecutive unsuccessful/non-responsive probes open the circuit for 30 seconds, and the state survives backend restarts and is visible to other backend processes.
- A responsive endpoint resets transport-health failures even if its model identity does not match the requested model. Identity mismatch still prevents selection where identity verification is required.
- Persisted circuit-health rows are bounded to 128 endpoint URLs. Semaphore registries remain process-local and bounded to 128 endpoints.
- If every candidate circuit is open, a 10-second SQLite lease allows one backend process per endpoint to perform a recovery probe. A crashed process releases the endpoint after the lease expires.
- Runtime Pool behavior, persisted circuit state, and process-local semaphore limits are documented in `AGENT_RUNTIME_POOLS.md`.

## Source-level regression coverage

The Agent execution unit tests include coverage for:
- circuit opening after three failures and recovery after a successful probe;
- persistent circuit state surviving a new SQLite pool/backend restart;
- filtering open candidates and retaining one recovery candidate;
- a SQLite-backed half-open lease preventing duplicate recovery probes against the same endpoint;
- shared-runtime exclusion for isolated specialist roles;
- bounded/default pool capacity.

These are source-level tests only until executed against the current commit.

## Validation status

**Not yet runtime-verified.** The SQLite-backed circuit state and its restart regression test are committed, but the current HEAD has not been built or tested on the target Windows workstation. All commits in this implementation batch use `[skip ci]`; a skipped pipeline is not evidence of compilation or test success.

Before treating this slice as production-accepted, run from a clean checkout:

```powershell
cargo fmt --manifest-path backend/Cargo.toml --all -- --check
cargo check --manifest-path backend/Cargo.toml --locked
cargo test --manifest-path backend/Cargo.toml --locked
cargo check --manifest-path asset-agent/Cargo.toml --locked
cargo test --manifest-path asset-agent/Cargo.toml --locked
```

Also run the runtime-pool integration checks against independent Architect, Developer, Reviewer, and Tester model endpoints. Verify timeout, wrong-model response, all-circuits-open recovery, concurrent recovery attempts, endpoint rotation, and backend restart behavior. Record command, exit code, commit SHA, and log artifact. Do not mark a suite passed if it was not executed.

## Explicit limitations carried forward

- Circuit health is persisted in the Agent SQLite database. Semaphore permits remain process-local and are not shared across multiple backend processes.
- The all-circuits-open fallback uses a persisted per-endpoint half-open lease. The same endpoint has at most one active recovery probe until the lease expires, although separate endpoints can be probed concurrently.
- Transport health is advisory and distinct from requested-model identity.
- A model endpoint that responds but reports an unexpected model remains transport-responsive; identity policy still controls whether it can be selected.
- The pool does not replace RuntimeManager's primary/failover lifecycle.

## Phase 4 entry

Phase 4 should begin with **Asset Agent OS Sandbox enforcement**, not merely more resource quotas.

Required work:
1. Define explicit per-job read/write path grants and deny-by-default filesystem access.
2. Define network policy separately from filesystem policy.
4. Add Windows restricted-token/AppContainer or equivalent supported isolation, without breaking Blender's explicitly granted executable, library, project, and output paths.
5. Keep Job Object and RLIMIT controls as resource ceilings; do not describe them as filesystem/network isolation.
6. Add hostile-child escape tests, process-tree termination tests, and platform-specific E2E evidence.
7. Preserve a compatibility mode only when explicitly configured and visibly report its weaker security boundary.

Phase 3 Runtime Pool source implementation is closed as a development slice. Production acceptance remains gated on the validation above. This record intentionally carries those validation items into the next engineering pass rather than claiming unexecuted tests passed.
