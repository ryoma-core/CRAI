# CRAI Memory Lifecycle

## Scope

The Backend keeps run-scoped, assembled system context in the User SQLite database as temporary Working Memory. Conversation messages remain authoritative in the existing conversation tables and are not copied into this cache.

## Lifecycle

- Each query execution may store its assembled system messages and bounded reasoning-plan metadata under its QueryExecution ID and optional conversation ID.
- The cache is limited to 512 KiB per run and receives a 30-minute expiry.
- Successful QueryExecution completion deletes that run's Working Memory immediately.
- Error paths, process termination, and abandoned runs are covered by a background expiry sweep every 60 seconds.
- Cleanup is bounded to 500 expired rows per pass and ordered by expiry.
- The worker performs a passive WAL checkpoint; it does not run blocking VACUUM automatically.

## Storage policy

Working Memory is transient and is not a source of truth. Session history remains in the existing conversation/message tables. Each new request reconstructs its context from the supplied conversation history and current retrieval results rather than depending on a previous run's cache entry.

The cache is stored in the existing User DB, with expiry and session indexes. Deleting rows makes pages reusable by SQLite but does not guarantee immediate shrinkage of the database file. WAL checkpointing bounds WAL growth where readers permit it. Physical database compaction is an explicit maintenance operation and is intentionally not run on the request path.

## Validation

Unit tests cover run-scoped deletion, bounded expiry cleanup, and rejection of oversized context without partial persistence.
