# Importer Safety Follow-up

The table importer now excludes SQLite generated/hidden columns from the
writable projection and rejects a primary key that is not writable. PostgreSQL
target readback rejects key predicates that would exceed a conservative
60,000-bind budget. Large composite keys therefore fail closed rather than
building an oversized query.
