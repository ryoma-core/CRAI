# CRAI Agent Engineering Rules

These rules are permanent implementation constraints, not optional style suggestions.

## Systems and data processing
- Optimize total work, not memory usage in isolation. Prefer one-pass processing when the working set fits safely.
- Do not split, serialize, reconstruct, merge and split the same dataset repeatedly just to lower peak memory.
- Avoid redundant parsing, copies, allocations, hashing, embedding generation and full-corpus scans. Reuse only when identity and invalidation are correct.
- Select algorithms and data structures for the actual workload. Measure before adding SIMD, lock-free structures, manual packing or complex indexes.
- Use bit flags for independent bounded flags; use enums/state machines for mutually exclusive states. Keep external APIs and diagnostics readable.
- Preserve bounds checks, overflow handling, synchronization, authorization, integrity checks, transactions and crash recovery.

## Graphics and assets
- A polygon is a face, not necessarily a triangle. Report source polygons separately from evaluated/exported triangle counts.
- Add geometry when it improves silhouette, deformation, close-up shape or collision. Do not blanket-tessellate flat surfaces.
- Prefer material/texture detail for appearance-only features when it is cheaper and visually adequate.
- Never blindly decimate or overwrite the source mesh. Preserve source assets and validate a separate LOD candidate.
- Do not invent universal triangle limits. Apply only project-configured `geometry_budget` values: scene totals for evaluated triangles, evaluated vertices and material slots, plus per-object evaluated triangle/vertex ceilings. Report over-budget conditions as warnings, never automatic decimation.
- Measure unique mesh data separately from per-instance rendering work. When using Blender's dependency graph, evaluate each unique object once and multiply by its instance count rather than rebuilding the same evaluated mesh per instance. Never report source or evaluated geometry estimates as measured GLB size or VRAM.

## Required engineering behavior
State workload, hot path, data scale, correctness constraints and candidate trade-offs before a substantial optimization. Run correctness tests first; report benchmark evidence separately. If measurements are unavailable, label the optimization as unverified.
