# CRAI Game E2E Harness Contract

CRAI's approval-gated `game_e2e` Toolchain Job runs exactly:

```powershell
cargo test --locked --workspace --test crai_e2e -- --nocapture
```

The target is project-owned. Add `tests/crai_e2e.rs` to a workspace member package before requesting the job. CRAI does not generate or edit this test file automatically.

## Recommended coverage

- Initialize the real game plugin stack in a headless test configuration.
- Advance startup and update schedules and assert required bootstrap resources/entities exist.
- Verify the initial scene loads and expected gameplay entities spawn.
- Exercise one representative player input/state transition.
- Exercise one representative interaction or gameplay rule.
- Verify scene transition and teardown do not leave invalid state.
- Load a representative production GLB and assert its expected scene entities are instantiated.

## Test design constraints

- Prefer `MinimalPlugins` and project-specific headless plugins where possible. Avoid opening a display window or requiring a physical GPU for logic-level E2E.
- Use deterministic fixtures and bounded frame/update loops. Do not add unbounded sleeps.
- Keep test assets inside the project and use stable relative paths.
- Assert observable game state, not only that the app process starts.
- Keep rendering, GPU-driver, platform-input and multiplayer-network tests in separate environment-specific suites when they cannot run headlessly.

## Execution and safety

- The paired Asset Agent executes the fixed Cargo target only after explicit Asset Workspace approval.
- The existing Cargo.lock is mandatory and Cargo runs with `--locked`.
- The worker enforces its standard timeout, cancellation polling and process-tree termination.
- A successful Cargo exit means the selected integration tests passed. It does not prove every gameplay path, visual correctness, or production performance.
