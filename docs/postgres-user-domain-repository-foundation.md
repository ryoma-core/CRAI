# PostgreSQL User Repository Foundation

Migration 0015 creates PostgreSQL-native User-domain tables for conversations,
messages and attachments, including cascade behavior and lookup indexes.
`backend/src/postgres.rs` exposes additive repository primitives for creating,
reading, listing and archiving conversations and creating/listing messages.

These functions are deliberately not wired into HTTP handlers yet. The
existing SQLite implementation remains authoritative. Before call-site cutover,
the migration must account for existing rows, timestamp representation,
message ordering, evidence JSON compatibility, and concurrent writes. This
step establishes the first bounded repository surface without silently
switching production traffic to empty PostgreSQL tables.
