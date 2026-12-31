# PostgreSQL User repository foundation

The User-domain PostgreSQL repository currently exposes opt-in primitives for
conversations, messages, and attachment metadata.

## Operations

- Conversations: create, get, list, archive/unarchive, update title.
- Messages: create and list.
- Attachments: create metadata, list by message, delete metadata.

Attachment file bytes are not stored in PostgreSQL. The `file_path` value is a
locator into the configured file-storage backend. Deleting an attachment row
does not delete the underlying file; storage cleanup must be handled by the
owning storage service.

## Migration and cutover boundary

Migration 0015 creates the User-domain tables. Startup foundation verification
requires migration version 16 and checks these tables plus the dependency-order
view introduced by migration 0016.

These repository functions are primitives only. Existing HTTP handlers and
SQLite data paths have not been switched to PostgreSQL. SQLite remains the
runtime source of truth until handler parity, data parity, rollback, and
end-to-end runtime verification are completed.

## Import checkpoint behavior

The import path performs an idempotent target upsert, reads the target rows
back, compares the ordered type-tagged checksum, and only then records the
batch ledger/checkpoint in a PostgreSQL transaction. A crash before checkpoint
commit can replay the upsert safely by primary key. The upsert and checkpoint
are separate transactions, so this is replay-safe rather than a single atomic
write-plus-checkpoint transaction.
