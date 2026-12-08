# CRAI DAG Scheduler Recovery

## Dispatch safety

- A task may have at most one active `claimed` or `running` dispatch, enforced by a partial unique index.
- Claims use compare-and-swap predicates over dispatch status, attempt, retry deadline, scheduler enablement, and project capacity.
- Lease epochs fence stale workers. A reclaimed dispatch increments the epoch, so a previous owner cannot renew or finalize it.
- Dispatch-to-Agent-Run association and the transition to running are persisted together; finalization rechecks the lease owner and epoch.
- Failed dispatch recovery is bounded by retry attempts and exponential backoff. Recovery claims recheck capacity in the atomic update.
- A database read error while resolving a persisted Agent Run is not treated as proof that the run is missing. The recovery lease remains fenced for a later retry.

## Fault-injection coverage

The test suite includes:
- Duplicate active task dispatch rejection.
- Compare-and-swap recovery claim behavior.
- One-winner contention across independent SQLite pools.
- Injected recovery-claim write failure, verifying status, attempt, owner, and lease epoch remain unchanged.
- Stale worker fencing after lease reclamation.
- Retry backoff growth and cap.

These tests are source-level regression coverage. They must still be executed in the target Windows/OCI environment before a runtime acceptance claim is made.
