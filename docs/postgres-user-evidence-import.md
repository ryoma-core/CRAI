# PostgreSQL User, Evidence, and Runtime telemetry operator import

This is an explicit, one-shot maintenance operation. It imports the SQLite User domain (including Cold Archive catalog rows when all three source tables exist) and Evidence history into the configured PostgreSQL database, then runs identity/count and content parity checks. It does not delete or modify SQLite source rows and does not enable PostgreSQL write routing.

## Preconditions

1. Stop the normal CRAI Backend service and ensure no other process writes to the configured User SQLite database. The import uses a stable read transaction per domain, but User, Evidence, and Runtime telemetry are imported in separate transactions; source writes must therefore be quiesced for the entire operation.
2. Back up the SQLite User database and the PostgreSQL database.
3. Confirm `CRAI_POSTGRES_URL` points to the intended PostgreSQL database and the configured role can access the `user_domain` and `evidence` schemas.
4. Keep all `CRAI_POSTGRES_USER_WRITES`, `CRAI_POSTGRES_AGENT_WRITES`, `CRAI_POSTGRES_EVIDENCE_WRITES`, and `CRAI_POSTGRES_KNOWLEDGE_WRITES` flags disabled.
5. Do not delete, rename, or modify SQLite database files.

## Run

Run the existing `crai-backend` executable directly in the maintenance window with its normal environment and data paths, adding these two one-shot variables:

PowerShell:

```powershell
$env:CRAI_POSTGRES_IMPORT_USER_EVIDENCE = "1"
$env:CRAI_POSTGRES_IMPORT_CONFIRM = "IMPORT_USER_EVIDENCE_FROM_SQLITE"

# Invoke the existing CRAI Backend executable directly.
# Replace this path with the exact executable path used by the installed service.
& "C:\PATH\TO\crai-backend.exe"

$LASTEXITCODE
Remove-Item Env:CRAI_POSTGRES_IMPORT_USER_EVIDENCE
Remove-Item Env:CRAI_POSTGRES_IMPORT_CONFIRM
```

The executable exits after import and parity verification. It does not start HTTP listeners or background workers in this mode. A non-zero exit code means the operation failed; inspect the emitted error and do not enable PostgreSQL write routing.

## Success criteria

The process must print import counts and successful parity results for:
- User conversations, messages, and attachments (full row-payload parity).
- Evidence query executions and retrieval runs (full parent payload parity).
- Evidence retrieval channel hits and fallbacks (full child payload parity).
- Cold Archive catalog content, when the source catalog tables exist.

The User-domain verifier compares full row payloads for conversations, messages, and attachments, including ownership references, content, Evidence Envelope JSON, metadata, sequence numbers, and normalized timestamps. Cold Archive catalog content is verified separately when its source tables exist.

## After the operation

Do not enable any `CRAI_POSTGRES_*_WRITES` flag solely because the import command exited successfully. Review every parity line, retain the SQLite source and backups, and complete the remaining User payload parity, Knowledge/Runtime/Telemetry cutover checks, and rollback rehearsal first.

## Runtime telemetry import

The same one-shot operator mode also imports historical native Runtime telemetry from the Agent SQLite database into PostgreSQL `telemetry.native_runtime_telemetry` and `telemetry.native_moe_layer_telemetry`. The importer preserves sample and layer IDs, rejects identity collisions, checks each sample's declared layer count, and runs inside a PostgreSQL transaction. The operator mode compares source and target sample counts, then verifies every telemetry sample and per-layer payload field-by-field.

The parity check covers the stored telemetry sample and layer columns, but it does not establish full Agent/Runtime domain cutover readiness. Keep SQLite as the rollback source and do not enable Runtime/Agent PostgreSQL write routing based on this check alone. The remaining Agent, Knowledge, and Runtime domain imports still depend on reviewed table contracts and successful execution of the full reviewed-table workflow.


## Full reviewed-table import (Agent, Knowledge, Runtime, and remaining domains)

A separate offline mode imports every SQLite table that already has all of the following recorded in PostgreSQL:

- reviewed ownership and an approved `copy` or `rebuild` import mode;
- a non-cyclic dependency order;
- a registered migration run tied to the current source schema fingerprint;
- an approved and applied target DDL;
- a resumable per-batch import ledger.

The mode is intentionally separate from the User/Evidence/Telemetry one-shot workflow. It processes both the User and Agent SQLite source databases, routing each reviewed table to its registered PostgreSQL target schema. Tables without a complete reviewed contract are skipped and remain blocked in the coverage report. Coverage also checks whether each registered target table actually exists in its approved PostgreSQL schema; missing target DDL is reported as `target_ddl_not_applied` before the import loop is entered. The report includes the registered target schema/table so an operator can resolve the exact missing mapping. It does not infer table ownership or create/approve DDL.

PowerShell example (replace the executable path with the installed binary path):

```powershell
$env:CRAI_POSTGRES_IMPORT_ALL_REVIEWED = "1"
$env:CRAI_POSTGRES_IMPORT_CONFIRM = "IMPORT_ALL_REVIEWED_SQLITE_TABLES"
$env:CRAI_POSTGRES_IMPORT_BATCH_SIZE = "250"

# Ensure every CRAI_POSTGRES_*_WRITES flag is disabled and stop all
# CRAI processes that can write to either SQLite source database.
& "C:\\PATH\\TO\\crai-backend.exe"
```

The operation is resumable from its durable per-table batch ledger. A table is only finalized after structural, foreign-key, and import-ledger validation. The mode does not enable PostgreSQL write routing and does not modify or delete SQLite.

This import mode is not a domain cutover approval. After import, configure and run the reviewed live-domain checksum/parity inventory for each domain. Do not freeze or cut over a domain until every required table has matching live source/target content digests and the rollback window has been operationally verified.
