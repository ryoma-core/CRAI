# Import Runner Recovery Corrections

The dependency-ordered runner also selects tables left in `validating`
after interrupted finalization. Such tables skip data replay and retry
finalization directly.

FK target inspection reads the referenced schema from information_schema and
resolves referenced SQLite tables only within the same source database. This
avoids ambiguous mappings when user and agent databases contain identical
table names.
