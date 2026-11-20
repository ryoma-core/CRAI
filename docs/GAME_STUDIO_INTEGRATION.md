# CRAI Game Studio Integration

## Purpose

This document records the CRAI-native adaptation of concepts from the public
Claude-Code-Game-Studios project:
https://github.com/Donchitos/Claude-Code-Game-Studios

This is an architectural adaptation, not a vendored copy. The upstream project
is built around Claude Code agents, slash-command skills, shell hooks and
repository-local configuration. CRAI is a local Axum + React application with
workspace permissions, patch proposals, audit records, project memory and
evaluation infrastructure. Upstream-specific commands and shell scripts are
therefore not executable CRAI components.

## Integration principles

1. Reuse the studio's domain separation, staged workflow, artifact checks,
   review gates and lightweight-to-deep rigor model.
2. Keep the existing CRAI Phase 0-18 roadmap. This integration does not add or
   renumber roadmap phases.
3. Reuse CRAI workspace tasks, plans, semantic analysis, manifests, memory,
   patch batches, permission grants and execution audit. Do not create parallel
   task or patch stores.
4. A plan is not execution. File modifications remain proposals until the
   existing permission and approval flow authorizes them.
5. A successful parse, generated document or model assertion is not runtime
   verification. Record test output and runtime evidence separately.
6. Role names describe expertise and responsibility. They do not imply that
   multiple models or autonomous parallel agents are available in every runtime.

## Adapted studio layers

- Director: resolves product-level goals, scope and cross-domain tradeoffs.
- Department lead: owns a domain plan and its review criteria.
- Specialist: performs bounded analysis or implementation within an assigned
  domain.
- QA / release: validates acceptance criteria, regression evidence and release
  readiness.

CRAI may route work to one local model with role-specific prompts. A real
multi-agent execution engine is a later implementation concern, not assumed
here.

## Workflow stages

The studio workflow is represented as project lifecycle metadata, independent
of CRAI's roadmap phases:

1. Discover: inspect repository, manifests, engine and project constraints.
2. Define: capture brief, systems, constraints and acceptance criteria.
3. Architect: record system boundaries and architecture decisions.
4. Prepare: create tasks, dependencies, tests and asset specifications.
5. Implement: propose bounded code changes and review diffs.
6. Verify: run tests, inspect runtime behavior and retain evidence.
7. Release: summarize changes, known issues and rollback instructions.

A project can choose a lightweight path. Optional design artifacts must not
block a small prototype. Required safety, build and acceptance checks remain
mandatory when applicable.

## Rigor profiles

- minimal: brief, next actionable task, focused implementation, smoke check.
- standard: architecture notes, dependency-aware tasks, code review and tests.
- full: cross-domain review gates, ADRs, regression evidence, performance and
  security checks, release readiness.

The selected profile changes process depth, not truthfulness or safety. A gate
that could not run is NOT ASSESSED, never PASS.

## Gate result contract

Every review gate should produce:
- gate_id and reviewer_role
- scope and input artifact references
- verdict: approved, concerns, rejected, not_assessed
- findings with severity and file/evidence references
- required_actions
- checked_at and evaluator identity

Verdict ordering is conservative: rejected blocks progression; not_assessed
never counts as approval; concerns requires an explicit disposition; approved
only means the stated gate criteria were checked.

## Project-scoped rules

Rules should be attached to normalized project-relative globs and carry:
- rule_id, pattern, domain, severity, description
- validation method (static, manifest, test, runtime, manual)
- enabled flag and version

Never execute arbitrary scripts merely because a project rule references them.
Rule evaluation must be bounded, observable and permission-aware.

## Evidence and memory

Project decisions and lessons may be stored through CRAI project memory with
source paths and scan IDs where available. Memory must distinguish:
- observed repository facts
- user-approved decisions
- inferred assumptions
- unresolved questions

Do not convert model-generated claims into verified facts without evidence.
Keep citation path/line checks distinct from semantic entailment checks.

## Mapping to existing CRAI capabilities

| Studio concept | CRAI capability to reuse |
|---|---|
| Project onboarding / code root | Workspace project registration and manifest |
| Workflow task list | Project tasks and dependency scheduling |
| Planning | Project plan endpoint |
| Project knowledge | Project memory |
| Codebase understanding | Workspace scan, semantic analysis, symbol/call graph |
| Impact analysis | Workspace intelligence |
| Code changes | Patch proposal and Patch Batch |
| Approval / rollback | Patch approval, application and recovery |
| QA and skill evaluation | Evaluation Harness and workspace evaluation |
| Traceability | Execution audit and project evidence |

## Non-goals for this integration

- Copying the upstream 49 agent prompts and 75 Claude slash commands wholesale.
- Running Claude Code shell hooks inside CRAI.
- Automatically executing build commands or applying patches without the
  existing permission and approval checks.
- Claiming semantic correctness from citation presence alone.
- Changing the user's Phase 0-18 roadmap numbering.
