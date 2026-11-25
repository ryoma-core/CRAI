# CRAI Graphics Performance Engineering Policy

## Purpose

Asset Agent must create assets that are visually appropriate and practical to load, render, animate and ship in a real-time game. The objective is not the smallest possible mesh. It is the least expensive representation that preserves the required silhouette, surface detail, deformation, collision and target-platform quality.

## Mesh terminology

A Blender mesh is built from vertices, edges and faces/polygons. A polygon is not necessarily one triangle: it may be a triangle, quad or n-gon. A renderer/export format commonly triangulates polygon faces into triangle primitives. Therefore, distinguish:

- Blender vertices, edges and polygons;
- evaluated loop triangles / exported triangle count;
- render vertices after splitting for UV seams, hard normals, tangents or other attributes;
- glTF primitives, materials and draw submissions.

Do not use polygon count as a substitute for exported triangle count. Use Blender's evaluated loop-triangle data for triangle measurement and inspect the exported GLB when exact target data is needed.

Textures are separate image resources, not polygons. Texture resolution, format, mip levels, compression and sampler usage contribute to memory and bandwidth independently of mesh topology.

## Geometry policy

Allowed:
- Additional geometry that materially improves silhouette, visible profile, close-up shape, deformation, joints, animation or required collision.
- Higher density on hero assets or assets expected to occupy substantial screen space, when the target budget supports it.
- Topology that supports clean deformation, shading, UV layout and stable export.
- Controlled bevels and subdivision when the resulting visual gain justifies the generated faces.

Discouraged:
- Uniformly dense tessellation over flat or visually featureless surfaces.
- Applying high subdivision levels without a visual or deformation requirement.
- Hidden/internal faces, duplicate overlapping surfaces and unused geometry.
- Excessively fragmented meshes/materials that multiply draw submissions without a real rendering need.
- Generating geometry to represent fine surface texture that can be represented by normal/bump maps or material detail.
- Creating multiple identical mesh datablocks where shared mesh data or instancing is appropriate.

Do not blindly decimate. Decimation can damage silhouette, UVs, normals, material borders, thin parts, hard-surface features, skinning and morph targets. Preserve the high-quality source and generate a separate, validated LOD. Never overwrite the source mesh or source .blend during optimization.

## Detail selection

Use geometry when the detail changes silhouette, parallax at expected viewing distance, deformation or collision requirements. Consider normal maps, bump maps, texture detail or shaders when the detail is surface appearance only. The right choice depends on target view distance, lighting, material, shader cost, texture bandwidth and platform.

## Rendering and memory dimensions

Inspect at least:

- triangle count and render-vertex implications;
- unique mesh datablocks versus object instances;
- material slots and resulting primitive/draw-call behavior;
- vertex attributes: position, normal, tangent, UV, color, joints and weights;
- index width and vertex/index buffer sizes;
- texture dimensions, formats, mipmaps and compression;
- skinning, morph targets and animation data;
- LOD transitions and visual errors;
- collision mesh complexity separately from render mesh complexity;
- GLB size and actual target-engine import/runtime behavior.

An estimate derived from Blender source mesh counts is not actual VRAM usage. Exporters may split vertices at attribute discontinuities, quantize or compress data; engines may allocate staging buffers, GPU buffers and additional copies. Report estimates as estimates and verify with the exported GLB and target runtime/profiler.

## Budgets

There is no universal triangle limit for every asset. Budgets must be selected by asset role, screen coverage, expected camera distance, animation/deformation needs, material count, target platform and scene density.

Use named profiles such as small prop, background prop, hero prop, modular environment and deforming character only when the project supplies explicit targets. Jobs may provide `parameters.geometry_budget` with scene-wide `max_evaluated_triangles`, `max_evaluated_vertices`, `max_material_slots` and per-object `max_evaluated_triangles_per_object`, `max_evaluated_vertices_per_object`. For example, `{"geometry_budget":{"max_evaluated_triangles":40000,"max_evaluated_triangles_per_object":12000,"max_evaluated_vertices_per_object":8000,"max_material_slots":12}}` is illustrative only, not a CRAI default. A missing or empty budget means "not configured", not "pass". Exceeding a configured budget produces a warning, never automatic decimation or destructive mutation.

Current Asset QA reads optional `parameters.geometry_budget` from the job manifest. Supported positive-integer keys are `max_evaluated_triangles`, `max_evaluated_vertices`, `max_material_slots`, `max_evaluated_triangles_per_object` and `max_evaluated_vertices_per_object`. These are scene-wide totals from the active dependency graph: evaluated triangles and vertices count every mesh instance, and material slots count per instance. QA evaluates each unique dependency-graph Object once, then multiplies its measured geometry by the instance count. The report records whether the dependency graph was in VIEWPORT or RENDER mode. Empty or absent configuration is reported as `not_configured`, not as a pass. Budget excess is a warning and never triggers automatic mesh mutation.

When a budget is exceeded:
1. Report the measured count and the configured target.
2. Identify the expensive mesh/material/texture contribution.
3. Determine whether the geometry is visible or functionally required.
4. Propose alternatives with expected quality impact.
5. Preserve the original and create a separate candidate.
6. Compare silhouette, normals, UVs, deformation, collision and target-engine rendering.
7. Accept only after visual and runtime validation.

## Asset QA policy

Structural QA should report counts and suspicious conditions. It must not equate "more triangles" with "bad asset" or automatically delete geometry. Distinguish warnings from errors:

- Errors: invalid/non-finite geometry, missing required data, broken references, invalid skinning or failed export/import.
- Warnings: high but unexplained density, duplicate/overlapping geometry, material proliferation, large textures, absent LOD where one is expected.
- Informational metrics: vertex/edge/polygon/triangle counts and estimated source geometry payload.

A warning should explain why the asset may be expensive and what evidence is needed. Visual quality and game-runtime compatibility are separate gates from structural QA.

## LOD and instancing

Use LOD when screen-space contribution decreases enough to justify switching geometry. Validate that triangle counts decrease, silhouette remains acceptable and transitions do not pop. Keep animation/shape-key constraints explicit. Use instancing for repeated identical geometry when the engine and material setup support it; do not merge unrelated objects if doing so harms culling, interaction, animation or material behavior.

## Target runtime

A successful Blender render or GLB export is not proof of game readiness. Load the GLB in the project's pinned Bevy version and validate scene hierarchy, primitives, materials, texture formats, coordinate conventions, skins, joint hierarchy, animation clips, morph targets and unsupported extensions. Measure frame time, draw calls and GPU/VRAM behavior in representative scenes where tooling permits.

## Required Asset Agent report

Include asset role/profile, Blender version, object count, unique mesh datablock count, source vertices/edges/polygons/triangles, depsgraph-evaluated vertices/edges/polygons/triangles, unique materials, material slots, deduplicated mesh-referenced textures and resolutions (including channels, bit depth, floating-point status and source extension), configured geometry-budget status, evaluated instance counts, estimated geometry payload with assumptions, LOD counts/ratios, warnings, and target-runtime verification status. Texture references are limited to materials assigned to mesh objects. Never label estimated bytes as measured VRAM.
