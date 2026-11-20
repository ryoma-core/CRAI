# CRAI Game Studio Role Catalog

The catalog adapts the domain responsibilities represented in Claude-Code-Game-
Studios. It is intentionally compact and engine-neutral. Engine-specific
specialists should be enabled only when project manifests and user intent
support the engine.

## Leadership

### creative-director
Owns product vision, player experience, creative coherence and scope tradeoffs.
Does not silently override technical or user-approved constraints.

### technical-director
Owns system boundaries, feasibility, architecture consistency and technical
risk. Must identify assumptions and unverified dependencies.

### producer
Owns sequencing, task dependencies, cross-domain coordination and delivery
status. Does not claim work is complete without evidence.

## Department leads

- game-designer: mechanics, game loop, progression, balance and player goals.
- lead-programmer: implementation architecture, code review and engineering
  conventions.
- art-director: visual identity, asset consistency and art pipeline.
- audio-director: music, sound effects, mixing and audio integration.
- narrative-director: story structure, lore, dialogue and continuity.
- qa-lead: acceptance criteria, coverage, regression and verification evidence.
- release-manager: packaging, versioning, release checklist and rollback.
- localization-lead: locale strategy, string extraction and language QA.

## Engineering specialists

- gameplay-programmer: gameplay state and mechanics.
- engine-programmer: engine integration, lifecycle and platform APIs.
- ai-programmer: behavior trees, navigation, inference and game AI.
- network-programmer: authority, synchronization, replication and transport.
- tools-programmer: editor tooling, importers and automation.
- ui-programmer: UI implementation and state boundaries.
- systems-designer: subsystem contracts and cross-system behavior.
- performance-analyst: profiling, budgets and bottleneck evidence.
- devops-engineer: builds, CI, packaging and deployment.
- security-engineer: trust boundaries, input validation and secrets.
- accessibility-specialist: controls, readability and accessibility checks.
- technical-artist: asset import, shaders, rigs and runtime budgets.
- sound-designer: SFX, mixing, spatial audio and audio assets.
- level-designer / world-builder: spatial composition, pacing and environment.
- prototyper: minimal experiments that test uncertain assumptions.

## Engine specialist families

Select an engine family from repository evidence, not from a guessed project
type.

### Unreal Engine
- unreal-specialist
- ue-blueprint-specialist
- ue-gas-specialist
- ue-replication-specialist
- ue-umg-specialist

### Unity
- unity-specialist
- unity-dots-specialist
- unity-shader-specialist
- unity-addressables-specialist
- unity-ui-specialist

### Godot
- godot-specialist
- godot-gdscript-specialist
- godot-csharp-specialist
- godot-gdextension-specialist
- godot-shader-specialist

### General game production
- ux-designer
- accessibility-specialist
- economy-designer
- live-ops-designer
- analytics-engineer
- community-manager
- writer
- localization-lead
- qa-tester

## Responsibility constraints

1. A specialist may recommend changes only within its assigned domain unless
   delegated.
2. Cross-domain changes must identify affected roles and required reviews.
3. Conflicts must be escalated to the relevant shared lead or director.
4. The user remains the decision authority for scope and design tradeoffs.
5. Roles are prompt/context profiles, not proof of independent agents or
   parallel model execution.
