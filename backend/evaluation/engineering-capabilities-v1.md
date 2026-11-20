# Engineering Capability Evaluation v1

## Status

Protocol definition only. This file does not contain fabricated gold answers or claim that any capability has passed.

## Evaluation principles

- Use isolated, reproducible fixtures for code-analysis tests.
- Use real project files only with the project owner's permission.
- Keep parser-backed results separate from heuristic results.
- Record CRAI commit, runtime/model identity, operating system, dataset version, and test date.
- A task is not verified merely because code was generated. User execution output is required for execution-level verification.

## Suite A: Workspace inventory

Verify that workspace scanning identifies language families for:
- Rust: .rs
- C/C++: .c, .h, .cc, .cpp, .cxx, .hpp
- Python: .py, .pyi
- JavaScript/TypeScript: .js, .jsx, .mjs, .cjs, .ts, .tsx, .mts, .cts
- Graphics shaders: .glsl, .vert, .frag, .geom, .tesc, .tese, .hlsl, .fx, .wgsl

Unknown extensions must remain unclassified. Language labels must not be interpreted as successful semantic analysis.

## Suite B: Read-only workspace file access

Verify GET /api/projects/{id}/file?path=relative/path:
- Reads UTF-8 files up to 1 MiB.
- Rejects empty, absolute, drive-prefixed, backslash-containing, and parent-traversal paths.
- Rejects symlinks whose canonical target is outside the connected project root.
- Rejects directories, missing files, binary/non-UTF-8 files, and files over the size limit.
- Does not modify project files.

## Suite C: Parser-backed code intelligence\n\nC, GLSL, and HLSL AST extraction use tree-sitter-c, tree-sitter-glsl, and tree-sitter-hlsl. Python AST extraction uses tree-sitter-python; JSON and TOML are structurally parsed with serde_json and toml; YAML and XML use dedicated Tree-sitter grammars. C++ AST extraction uses tree-sitter-cpp for namespaces, classes/structs, enums, function definitions, aliases, and include directives. This is syntax-tree extraction, not compiler semantic analysis: overload resolution, templates, macros, types, and cross-translation-unit symbols are not resolved.

For every implemented parser, prepare fixtures covering:
1. Public and private declarations.
2. Nested modules, namespaces, and packages.
3. Imports/includes and aliases.
4. Duplicate names and overloaded declarations where applicable.
5. Syntax errors and invalid UTF-8.
6. Generated/vendor/build directories and size limits.
7. Cross-file references, including unresolved references.

Metrics:
- Symbol precision and recall.
- Dependency-edge precision and recall.
- Parse success rate.
- Explicit unsupported/partial coverage rate.

## Suite D: Engineering task workflow

The project task API supports these lifecycle statuses: planned, in_progress, blocked, failed, implemented, awaiting_user_verification, verified, completed, and cancelled. Setting status to verified requires a non-empty user-provided verification_evidence string (up to 16,384 characters); code generation alone is not verification.

Create tasks from actual, reviewable repository changes. For each task record:
- User request and acceptance criteria.
- Relevant project files and retrieved references.
- Proposed plan and intended file list.
- Patch/diff and changed-file inventory.
- Static review findings.
- User-run build/test commands and unmodified output.
- Final status: planned, implemented, awaiting_user_verification, verified, blocked, completed, or cancelled.

Metrics:
- Acceptance-criteria coverage.
- Patch completeness.
- Unintended file-change count.
- Regression count.
- User verification outcome.

## Suite E: Domain-specific tasks

Build separate fixtures for:
- Windows/Linux internals and diagnostic reasoning.
- C++ and Rust code comprehension.
- Python automation and Blender API usage.
- Graphics pipeline and shader analysis.
- Bevy and Unreal project structure.
- React/TypeScript and backend API changes.

Every expected result must cite the fixture or versioned primary documentation used to label it. Blender tasks should be checked in the target Blender version by the user until a controlled Blender test runner exists.

## Reporting

Publish per-suite results and failure examples. Do not collapse retrieval, parser, generation, and execution outcomes into one aggregate accuracy score. A strong retrieval score does not prove that generated code builds or that a Blender scene is correct.
