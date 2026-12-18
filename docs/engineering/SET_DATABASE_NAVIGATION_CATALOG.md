# Set Database Navigation Catalog

Status: Logical file format proposal. Example ranges are illustrative only and are not allocated in the current database.

## Purpose

Keep the category tree shallow and let the LLM navigate by reading a small catalog and then requesting stable Element IDs. This file is a routing hint, not a content index and not the canonical source of truth.

## Category depth

Use one broad Category plus at most one subcategory:

- `Rust -> Memory`
- `Rust -> Async`
- `Windows -> File System`

Do not create a third level for every implementation detail. Fine-grained information belongs in Element metadata, tags, relationships, and Experience content.

## Example catalog

```text
# SET-NAVIGATION-CATALOG
# format_version=1
# manifest_generation=42

[Rust]
Memory:       120000-120499
Concurrency:  120500-120799
Async:        120800-121099
FFI:          121100-121299

[Windows]
Process:      220000-220299
Memory:       220300-220599
File System:  220600-220899
Security:     220900-221099
```

These are examples, not actual IDs.

## Lookup protocol

1. LLM reads this compact file.
2. Selects a category/subcategory based on the task.
3. Requests the listed ID range or ranges.
4. Set DB resolves the IDs and returns bounded candidates.
5. Retrieval refines candidates using metadata, BM25, and optionally ANN.
6. The LLM receives selected records and stable source IDs.

## Correctness rules

- Element IDs are stable and never renumbered.
- ID ranges are reserved/owned by a category namespace; new allocations cannot overlap another category's range.
- Categories can own multiple ranges as they grow.
- The catalog is generated from the authoritative manifest and includes its generation number.
- A catalog with a stale generation is rejected/refreshed, not trusted.
- One Element may be reachable from multiple categories without duplicating the canonical record.
- Renaming categories changes labels, not IDs.
- ID ranges are routing hints. The database must still validate category membership and access rights for every lookup.
