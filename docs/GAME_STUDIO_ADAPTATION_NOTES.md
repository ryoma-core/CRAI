# Game Studio Adaptation Notes

## Upstream reviewed

Repository: https://github.com/Donchitos/Claude-Code-Game-Studios
Default branch: main

Reviewed concepts:
- 49-role studio hierarchy (directors, department leads, specialists).
- 75 workflow skills and 7 production-stage workflow catalog.
- 15 event hooks for validation, project lifecycle and agent audit.
- 14 path-scoped coding rules.
- 62 reusable document templates.
- Minimal / standard / full rigor profiles and director review gates.
- Engine-specific agent families for Unreal, Unity and Godot.
- Evidence requirement for player-visible changes and runtime checks.

## Decisions for CRAI

Adopt:
- Domain-separated role catalog.
- Stage-oriented workflow independent from CRAI roadmap numbering.
- Rigor profiles that scale paperwork and review intensity.
- Artifact-based gates with explicit NOT_ASSESSED state.
- Path-scoped rule metadata.
- Evidence-first closure and auditability.
- Engine families selected by repository evidence.

Adapt:
- Slash skills become future CRAI task recipes and orchestration prompts.
- Shell hooks become bounded backend validators and frontend feedback.
- Director gates become structured gate results, not autonomous authority.
- Agent hierarchy becomes role metadata and delegated task ownership.
- Template collection becomes generated templates on demand, not bulk project
  scaffolding.

Do not import:
- Claude-specific settings, permissions, Agent tool invocation syntax, shell
  scripts or slash-command files.
- Engine-specific source code that is not relevant to CRAI's own Rust/React
  implementation.
- 49 large prompt files as duplicated static context.

## Integration sequence

1. Land domain documentation and machine-readable workflow/role catalogs.
2. Add backend typed loading, validation and project workflow APIs.
3. Add UI controls for role/profile/stage and gate findings.
4. Add evaluation cases for workflow decisions and gate conservatism.
5. Add optional specialist prompts, selected per task and bounded by project
   rules and permissions.

This sequence keeps the first commit non-invasive and gives later code changes
a stable contract.
