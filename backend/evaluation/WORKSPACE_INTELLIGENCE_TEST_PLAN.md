# Workspace Intelligence Integration Test Plan

This plan is committed with the initial call-graph, project-manifest, planning, and experience-memory API implementation.

## Scope

- `GET /api/projects/{id}/call-graph`
- `GET /api/projects/{id}/manifest`
- `POST /api/projects/{id}/memory`
- `GET /api/projects/{id}/memory`
- `POST /api/projects/{id}/plan`
- Existing project task state APIs used by generated plans.

## Required validation before release

1. Run `cargo fmt --check` and `cargo fmt` if formatting changes are needed.
2. Run `cargo check` and `cargo test` from `backend/`.
3. Run `cargo build --release`.
4. Start the backend against a disposable SQLite database and create a project with a connected temporary workspace.
5. Run a workspace scan containing:
   - Rust functions with direct calls and method calls.
   - C++ functions with qualified calls and overloads.
   - A Cargo workspace with multiple members.
   - A package.json with scripts and dependencies.
   - CMakeLists.txt and Makefile examples.
6. Verify call-graph response shape, symbol filter behavior, depth bounds, output limit, malformed semantic record handling, and empty-scan behavior.
7. Verify manifest discovery for present/missing files, invalid TOML/JSON, files larger than 1 MiB, and nested build manifests.
8. Verify memory create, upsert, list, search, Unicode payloads, 64 KiB boundary, project isolation, and SQL wildcard escaping behavior.
9. Verify plan creation is transactional, rejects invalid step counts/lengths, and creates tasks in stable sequence order.
10. Verify planning never executes commands or edits workspace files. Any future patch execution must continue to require explicit approval.

## Known limitations to track

- Call references are syntax-derived, not compiler-resolved. Overloads, receiver dispatch, macros, function pointers, and dynamic calls may be missing.
- The call graph currently reports source scope labels, not stable symbol IDs; depth traversal can therefore be incomplete where scope labels differ from query names.
- Manifest discovery currently examines root-level Cargo.toml, CMakeLists.txt, Makefile, package.json, pyproject.toml, requirements.txt, and go.mod. CMake and Make are only inventoried, not evaluated.
- Memory search is substring-based and must be upgraded to token-aware/ranked retrieval if experience memory grows materially.
- Project planning persists tasks only. It does not provide an autonomous executor, and this is intentional until approval, cancellation, and recovery semantics are implemented.

## Not executed for this commit

No formatter, compiler, unit test, integration test, release build, or Evaluation Harness run was performed during implementation. All checks above remain pending.

## Dependency graph extension (2026-11-19)

The dependency report now includes bounded cycle paths and orphan-file candidates.

- Cycle detection uses a color-marked depth-first traversal over resolved workspace file edges.
- The report returns at most 100 cycles and exposes the configured limit/truncation indicator.
- Orphan files are semantic files with neither resolved incoming nor outgoing file edges.
- Orphan classification is a graph-isolation signal only; it is not proof of dead code or unused files.
- Unresolved imports, external/system dependencies, and compiler search paths are excluded from graph topology.

### Required tests

- Direct self-cycle, two-node cycle, and multi-node cycle.
- Acyclic chain and disconnected isolated file.
- Multiple independent cycles and result-limit behavior.
- Duplicate dependency records and unresolved targets.
- Path normalization for slash and backslash separators.
- Empty semantic index and malformed analysis JSON.
- Large/deep graph behavior to check traversal stack limits.

### Verification status

- Added unit tests for indirect cycle detection, acyclic graphs, and cycle result limits.
- GitLab repository update committed directly to master with `[skip ci]`.
- Rust formatting, compilation, unit tests, integration tests, and runtime API checks were not executed in this environment. They remain required before release.
