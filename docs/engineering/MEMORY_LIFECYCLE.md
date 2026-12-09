# CRAI Memory Lifecycle

## Scope

The Backend stores the assembled system context for each QueryExecution as run-scoped Working Memory in the User SQLite database. Conversation messages remain authoritative in the existing conversation tables and are not copied into this temporary store.

## Lifecycle

- Working Memory is associated with its QueryExecution ID and optional conversation/session ID.
- Working Memory has no application-level per-run limit on serialized context size, retrieval item count, or retrieval payload size. Agents are not failed merely because a logical workload exceeds an arbitrary quota. Actual database, filesystem, process-memory, and SQLite integer/storage constraints still apply.
- Working Memory is deleted for that exact QueryExecution after the answer has been successfully persisted.
- Concurrent executions in the same session remain isolated because deletion is scoped by QueryExecution ID.
- Errors or abandoned executions do not trigger time-based deletion. Working Memory remains until the corresponding QueryExecution becomes terminal or explicitly releases it.
- A background worker runs every 60 seconds. It deletes only rows whose authoritative QueryExecution status is `answered`, `interrupted`, or `failed`, then requests a passive SQLite WAL checkpoint. Unmatched rows are preserved because their owner state is unknown.
- Automatic VACUUM is not run.

## Storage policy

Working Memory is temporary execution state, not a source of truth. Session history remains in the existing conversation/message tables. A new request reconstructs its context from conversation history and current retrieval results rather than depending on a previous execution's Working Memory.

The legacy `expires_at_unix` column is retained for compatibility with existing User DB files, but it is not used for expiry. New rows set it to the maximum signed 64-bit value. The expiry index is removed. `context_bytes` records the serialized context size for observability; it does not enforce a per-run quota.

Deleting a run's row makes its SQLite pages reusable but does not guarantee immediate shrinkage of the database file. WAL checkpointing helps manage WAL growth where readers permit it. Physical database compaction remains an explicit maintenance operation.

## Validation

Unit tests cover QueryExecution-scoped deletion, large context and retrieval payload persistence without application-level per-run quotas, idempotent evidence upserts, and the absence of time-based expiry.


## Query-scoped retrieval evidence

Working Memory now has a child table, `working_memory_retrieval_items`, for evidence
attached to one QueryExecution. Knowledge retrieval stores the selected chunk content
and source metadata (generation, document, path, chunk ID, score, and source hash).
The durable Knowledge Generation remains authoritative; the child rows are temporary
execution context, not a second Knowledge source of truth.

The composite key `(run_id, source_kind, source_id)` makes retries idempotent.
The foreign key uses `ON DELETE CASCADE`, so releasing one QueryExecution removes
only that execution's temporary evidence. Concurrent executions remain isolated.
There is no application-level cap on the number of evidence items or their combined
content and serialized metadata size. Evidence writes remain transactional and
idempotent. Storage exhaustion and database errors are surfaced as infrastructure
failures rather than translated into arbitrary workload-quota rejections. The read
API supports context reassembly and diagnostics without mutating the source.

Archive Retrieval will use the same run-scoped item contract with
`source_kind = archive_message` (or another explicit archive record kind). Archive
files and their catalog entries must remain immutable when a QueryExecution releases
its temporary retrieval context.

## Validation additions

- Retrieval evidence is isolated by QueryExecution ID.
- Repeated insertion of the same source is idempotent and updates the temporary copy.
- Releasing one run cascades only its child evidence rows.
- Durable Knowledge Generation and Archive files are not modified by Working Memory cleanup.


## Cold Archive and Working Memory handoff

The Cold Archive is a separate immutable storage tier, not the existing
`conversations.is_archived` UI flag. Personal conversations older than 180 days
can be serialized as JSONL and compressed with Zstandard. The catalog stores both
the compressed-file SHA-256 and the uncompressed-payload SHA-256. The active
Knowledge Generation is not modified.

Cold Archive retrieval is attempted only after active Knowledge retrieval returns
fewer than two chunks. Retrieved archive messages are added to the same
QueryExecution-scoped Working Memory evidence table with source kind
`archive_message`; they retain archive ID and archive SHA-256 provenance. Releasing
the QueryExecution removes only these temporary evidence rows, not the archive.

The daily compaction worker is opt-in through
`CRAI_COLD_ARCHIVE_AUTO_COMPACT=true`; it waits 24 hours after startup before its
first run. The manual compact endpoint is available independently. Project-owned
conversations, conversations with attachments, and conversations linked to active
or unknown QueryExecution states are excluded. A global active execution lease
also pauses compaction to avoid racing an in-flight chat.

Restoration recreates the conversation and messages using their original IDs,
then relinks QueryExecution message references. It refuses to overwrite a
conversation already present in the live database. Archive files remain available
after restoration, and the catalog marks the conversation as restored so archive
search does not return a duplicate.


### Retention boundaries and retrieval limits

- Hot (<30 days) and Warm (30-180 days) remain in the User SQLite database.
  Warm is currently a policy band, not a separate physical storage engine.
- Cold (>180 days) is compacted one personal conversation per immutable
  JSONL+Zstandard file.
- Each archive is bounded to 64 MiB uncompressed/compressed and 8 MiB per
  individual message. Oversized conversations remain in SQLite.
- Attachments and project-owned conversations remain in SQLite.
- QueryExecution and RetrievalRun audit rows remain in SQLite. Their nullable
  message references are recorded in the archive and re-linked on restore.
- Archive lexical retrieval runs only when active Knowledge retrieval returns
  fewer than two chunks. It searches a bounded token index, verifies the archive
  SHA-256 and payload SHA-256 before decompression, and contributes at most five
  message excerpts of 12,000 characters each to the current QueryExecution.
- Archive lexical overlap is not an RRF/vector score. The context and retrieval
  trace label the score type separately.
- Working Memory stores only the bounded excerpt and archive provenance. The
  immutable archive retains the full message for later restoration.


## Cold Archive crash recovery and integrity hardening

Startup reconciliation now examines unregistered final archive files instead of
leaving every orphan for manual intervention. A candidate is recovered into the
catalog only when it is a bounded regular file, its Zstandard payload is readable,
its JSONL records are structurally consistent, its filename contains a valid
archive UUID, and the original conversation is absent from the live database.
The catalog, conversation summary, and lexical term index are rebuilt in one
SQLite transaction. If the original conversation is still live or the file is
invalid, the orphan is preserved and reported rather than deleted.

Every archive read verifies the compressed SHA-256, decompressed payload SHA-256,
declared uncompressed size, and catalog record count. Any mismatch marks the
catalog entry `corrupt` and prevents search or restore from consuming it.

Staging files are not removed merely because another Backend instance starts.
Only regular staging files older than 24 hours are eligible for startup cleanup,
so a second process cannot delete a file that a live compaction worker is writing.


## Project Experience Memory retrieval consolidation

The project Experience Memory keeps its original action-level observations in
`agent_experiences`. Retrieval consolidates matching observations by the
stable `action_type` and `outcome` pair instead of presenting repeated rows as
independent memories. Each returned group retains its observation count,
average recorded confidence, first/last observation timestamps, and up to three
distinct bounded summaries.

The backend now materializes a persistent per-project consolidation snapshot in
`agent_experience_consolidations`. Refresh runs in a SQLite immediate transaction,
reads a bounded window of the latest 5,000 observations, groups by the stable
`action_type` and `outcome` pair, and stores group observation count, average
confidence, first/last timestamps, and up to three distinct bounded summaries.
Each group also carries action-level observation/failure counts and a failure
ratio so recurring failure-prone actions remain visible beside successful
outcomes. Failure categories are explicit terminal outcomes, not inferred from
free-form summaries. A SHA-256
fingerprint of the input window makes refresh idempotent: unchanged source data
reuses the stored snapshot, while new or modified observations replace it
atomically. The original `agent_experiences` rows remain untouched.

Retrieval ranks persisted groups against the current query and returns at most
three relevant groups. If snapshot refresh fails, the existing bounded
read-only retrieval path remains available as a fallback. The consolidation
window is limited to the latest 5,000 observations per project. Success and
failure outcomes remain separate groups, and the resulting context is advisory
rather than an instruction or a guarantee that a past outcome will recur.
Persistent semantic clustering, contradiction resolution, and cross-project
memory remain future work.


## Category-first experience retrieval

Experience retrieval now applies lexical relevance filtering in SQLite before
loading experience rows into application memory. Query terms are matched against
the existing category, tags, situation, decision, rationale, and outcome fields;
the newest 128 matching active experiences form the bounded candidate set, from
which the existing confidence, provenance, tier, and retention scoring selects
the final examples. Persisted similarity relations are still expanded only
from selected experiences.

The existing category field is the taxonomy key. Producers should use a
bounded hierarchical path such as `rust/windows-internals`,
`game-development/bevy/character-controller`, or
`systems/active-directory/replication`. This keeps the existing SQLite schema
and category projection compatible while separating unrelated domains before
similarity consolidation. Categories should be specific enough to isolate
unrelated work; tags provide secondary retrieval terms rather than replacing
the category path.
