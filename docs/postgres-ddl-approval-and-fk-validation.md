# DDL Approval and Foreign-Key Mapping

Migration 0014 adds an explicit approval record for generated DDL candidates.
The backend can generate a candidate, store its SHA-256 and reset its status
to pending. An operator must explicitly change that row to approved after
review. Applying the candidate rechecks the stored checksum under a row lock
and executes the exact approved statement in the same transaction as the
applied-state update.

The candidate generator remains intentionally conservative: it does not emit
defaults, indexes, generated columns or foreign keys. Approval therefore
authorizes only the exact CREATE TABLE candidate, not semantic completeness
of the entire source schema.

A separate FK validator compares source/target column pairs, referenced table
names and update/delete actions. Cross-schema target ownership must resolve
back to the reviewed SQLite source table mapping. Composite FK sequence is
represented by its individual column pairs and compared after sorting.
