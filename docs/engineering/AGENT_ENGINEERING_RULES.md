# CRAI Agent Engineering Rules

These are permanent implementation constraints. Preserve their meaning when rendering compact prompts.

## Systems and data processing
- Optimize total execution cost across CPU, memory, I/O, data movement and synchronization. Prefer one pass when the working set safely fits; do not repeatedly split, serialize, reconstruct, merge or resplit the same data merely to reduce peak memory.
- Eliminate redundant parsing, copies, allocations, hashing, embedding generation and corpus scans. Reuse results only when identity and invalidation are correct.
- Choose algorithms and data structures for the measured workload. Measure before adding SIMD, lock-free structures, manual packing or complex indexes. Use bit flags for independent bounded flags, enums/state machines for mutually exclusive states, and keep APIs/diagnostics readable.
- Preserve bounds and overflow checks, synchronization, authorization, integrity validation, transactions and crash recovery.

## Graphics and assets
- A polygon is a face, not necessarily a triangle. Report source polygons separately from evaluated/exported triangle counts.
- Add geometry for silhouette, deformation, close-up shape or collision; do not blanket-tessellate flat surfaces. Prefer materials/textures for appearance-only detail when cheaper and visually adequate.
- Never blindly decimate or overwrite source meshes. Preserve originals and validate LOD candidates separately.
- Use only project-configured geometry budgets: scene totals for evaluated triangles, vertices and material slots, plus per-object evaluated triangle/vertex ceilings. Report violations as warnings, never automatic decimation.
- Measure unique mesh data separately from instance rendering work. Evaluate each unique Blender dependency-graph object once and multiply by instance count. Never present source/evaluated geometry estimates as measured GLB size or VRAM.

## Required engineering behavior
- Before substantial optimization, state workload, hot path, data scale, correctness constraints and trade-offs. Run correctness tests first; report benchmarks separately. If measurement is unavailable, label the result unverified.
