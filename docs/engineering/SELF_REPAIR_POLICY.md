# CRAI Self-Repair and Rollback Policy

## Patch safety

Patch Batch rollback is allowed only for a historically applied batch whose stored original/proposed hashes and current file contents match the recorded manifest. Unknown or externally modified content is never overwritten.

## Interrupted rollback recovery

Rollback preflight now accepts either:
- The exact applied SHA-256, meaning the file still needs restoration.
- The exact original SHA-256, meaning a prior rollback attempt already restored that file before interruption.

Any other digest, or any mismatch between stored original/proposed content and its recorded hashes, rejects the whole batch before further writes.

The operation skips files already restored, restores remaining applied files, and independently verifies every file against the original digest before committing proposal states, the rollback marker, repair lineage, and audit event in one database transaction. Compensation only reverts files changed by the current attempt; it does not undo exact restorations from an earlier interrupted attempt.

A completed rollback marker makes a repeated request idempotent. It returns the existing rolled-back result rather than applying writes again.

## Boundaries

- Historical Patch Batch status remains unchanged; rollback is represented by its separate durable marker.
- Human approval gates for patch application remain in force.
- Hash mismatch, path validation failure, patch lock contention, and database state conflicts remain fail-closed.
- A failed or interrupted rollback is resumable only when each file matches an exact recorded pre- or post-rollback hash. Unknown filesystem state requires manual investigation.
- Source-level tests do not replace execution of the rollback path against the real project filesystem.
