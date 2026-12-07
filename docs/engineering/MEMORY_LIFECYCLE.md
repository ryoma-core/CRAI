# CRAI Memory Lifecycle

## Scope

The Backend stores the assembled system context for each QueryExecution as run-scoped Working Memory in the User SQLite database. Conversation messages remain authoritative in the existing conversation tables and are not copied into this temporary store.

## Lifecycle

- Working Memory is associated with its QueryExecution ID and optional conversation/session ID.
- There is no application-level context-size limit or time-to-live expiry.
- Working Memory is deleted for that exact QueryExecution after the answer has been successfully persisted.
- Concurrent executions in the same session remain isolated because deletion is scoped by QueryExecution ID.
- Errors or abandoned executions do not trigger time-based deletion. Working Memory remains until the corresponding execution completes successfully and releases it.
- A background worker performs a passive SQLite WAL checkpoint only. It never deletes Working Memory.
- Automatic VACUUM is not run.

## Storage policy

Working Memory is temporary execution state, not a source of truth. Session history remains in the existing conversation/message tables. A new request reconstructs its context from conversation history and current retrieval results rather than depending on a previous execution's Working Memory.

The legacy `expires_at_unix` column is retained for compatibility with existing User DB files, but it is not used for expiry. New rows set it to the maximum signed 64-bit value. The expiry index is removed. `context_bytes` is retained as metadata only and does not enforce a size limit.

Deleting a run's row makes its SQLite pages reusable but does not guarantee immediate shrinkage of the database file. WAL checkpointing helps manage WAL growth where readers permit it. Physical database compaction remains an explicit maintenance operation.

## Validation

Unit tests cover QueryExecution-scoped deletion, acceptance of contexts larger than the former 512 KiB limit, and the absence of time-based expiry.
