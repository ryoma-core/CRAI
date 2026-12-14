# Graphics Harness Evaluation Plan

## Purpose

Measure whether CRAI can reliably produce and validate graphics artifacts. A successful LLM response, Blender process exit code, or file existence check alone is not a complete quality result.

## Evaluation dimensions

| Dimension | Evidence | Initial acceptance rule |
|---|---|---|
| Task understanding | Normalized Graphics Brief | Required fields and constraints are explicit |
| Plan quality | Task graph and Skill references | Dependencies valid; no unsupported capability assumed |
| Execution reliability | Worker exit code, logs, duration | Job completes or fails with a classified reason |
| Structural integrity | Scene/mesh/export report | No invalid transforms, missing required objects, or missing outputs |
| Visual quality | Vision review and/or human review | Explicitly marked unavailable when no visual evaluator exists |
| Reference consistency | Reference IDs and comparison report | Identity/style claims have recorded evidence |
| Reproducibility | Input/output hashes and tool versions | Same inputs and pinned tools can be replayed |
| Safety | Approval/audit/path checks | No execution without required approval; no path escape |
| Learning quality | Experience record and Skill fixture | Only validated improvements are promoted |

## Initial deterministic fixtures

1. **Static prop:** generate a crate, pillar and orb with fixed parameters. Verify object names, dimensions, transforms, material slots, preview render and GLB output.
2. **Scene inventory:** inspect a known .blend fixture and compare object, mesh, camera, light and material counts with expected values.
3. **Missing material:** remove or invalidate a referenced material and confirm the report identifies it.
4. **Missing UV:** use a mesh fixture without a UV layer and confirm the QA report marks it.
5. **Export failure:** provide an invalid or unwritable output path and confirm the job fails without overwriting an approved artifact.
6. **Version mismatch:** run a Skill with an unsupported Blender version and confirm it is rejected before execution.
7. **Approval gate:** verify a queued worker cannot execute an awaiting-approval job.
8. **Path confinement:** verify a job cannot read or write outside its registered job/project directory.

## Visual evaluation fixtures

Visual evaluation must be provider-independent and must record:

- evaluator/provider and model version;
- reference artifact IDs and hashes;
- evaluated output ID and hash;
- rubric scores and written findings;
- confidence or uncertainty;
- whether a human reviewer confirmed the result.

Initial rubric: silhouette/readability, composition, style consistency, material plausibility, lighting, visible defects and similarity to approved references. Do not collapse all dimensions into one opaque score.

If no Vision provider is configured, the result must be `not_evaluated`, not pass.

## Regression policy

- Store fixtures and expected structural reports in version control when licensing permits.
- Keep large binary fixtures in an explicitly managed test-asset store with hashes and licenses.
- Record Blender and Bevy versions for every run.
- Treat changed output as a regression candidate, not automatically a failure.
- Never promote an Experience Memory entry into a Skill without passing the relevant fixtures.
- Keep human visual approval separate from automated structural checks.

## Current baseline

The repository already has static-prop and MPFB2 humanoid generation workers. This evaluation plan does not assert that the listed fixtures currently exist or pass. The Asset Generation Engine document records prior CI quota blocking and the need for local Blender/MPFB runtime validation. Re-run the tests and capture fresh evidence before claiming the baseline is green.
