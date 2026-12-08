# Self-Repair Patch Rollback Fault-Injection Acceptance

## Implemented recovery contract

Patch Batch rollback performs hash preflight for every file before writing. Each file must match either its exact applied digest or its exact original digest from a previously interrupted rollback. Unknown content is never overwritten.

- If a file is already restored, a retry skips that file.
- If a later file restore fails, already restored files are compensated back to the applied content where their digest still matches the expected original.
- Rollback metadata, patch status, repair lineage, and audit records are committed in one database transaction after post-write hash verification.
- If the database/audit transaction fails, it is rolled back and the restored files are compensated back to their applied content.
- A completed rollback is idempotent and preserves the historical Patch Batch status.

## Added fault-injection coverage

The HTTP lifecycle test `patch_batch_http_contract_preserves_frontend_field_names_through_lifecycle` now exercises two additional paths:

1. A batch-scoped test hook interrupts after the first file is restored. The first request must leave no completion marker. A second request recognizes the already-restored file, restores the remaining file, and commits the final rollback marker.
2. A batch-scoped audit-persistence failure is injected after file restoration. The transaction must abort, compensate the file back to its applied content, and leave no rollback marker. A retry must then complete successfully.

Both hooks are compiled only under `cfg(test)`; they are not runtime production switches.

## Run

From the repository root on the Windows validation workstation:

```powershell
cargo test --locked patch_batch_http_contract_preserves_frontend_field_names_through_lifecycle -- --nocapture
```

Or run the full repository acceptance script:

```powershell
./test.ps1
```

## Live operational acceptance

Use a disposable project workspace only. Verify the real process-interruption path separately from the test hook: interrupt Backend execution after one file has been restored, restart the Backend, retry the same rollback, and verify every original SHA-256, the rollback marker, repair lineage, and audit event. Also inject a real SQLite/audit write failure and verify compensation leaves the applied file contents intact until a later retry succeeds.
