# Reviewed Database Import Orchestration

`import_reviewed_database` iterates registered, explicitly reviewed tables in
the catalog dependency order. It skips excluded/provenance-only/unreviewed
tables and refuses tables whose target DDL has not already been applied.
Each eligible table is imported with the resumable table importer and then
finalized with row-count, batch checksum, PK and FK mapping checks.

The function does not generate or approve DDL. Operators must first review
the ownership contract, create and approve DDL candidates, apply the approved
candidate, and register the table import. Cyclic dependency tables are omitted
from automatic ordering and require a separately designed deferred-constraint
or staged-import strategy.
