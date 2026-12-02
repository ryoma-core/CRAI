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
- Establish a multiplayer session with at least two peers and assert both reach the expected connected state.
- Replicate a state change and assert the authoritative and remote views converge.
- Disconnect and reconnect a peer and verify session recovery without duplicate entities or stale ownership.
- Replay a captured deterministic input sequence and compare a stable world/state hash.
- Capture a representative rendered frame and assert a project-defined pixel-level visual invariant (for example, a required HUD region, expected color range, SSIM/PSNR bound, or image-difference threshold).

The Asset Agent performs a bounded workspace scan for one or more `tests/crai_e2e.rs` integration targets before execution. The combined harness must declare test functions with these exact prefixes and test attributes:

- `crai_e2e_startup`
- `crai_e2e_scene_spawn`
- `crai_e2e_player_input`
- `crai_e2e_gameplay_interaction`
- `crai_e2e_multiplayer_session`
- `crai_e2e_network_replication`
- `crai_e2e_disconnect_reconnect`
- `crai_e2e_deterministic_replay`
- `crai_e2e_visual_qa`

The Asset Agent now requires all nine categories, including multiplayer lifecycle, replication, reconnect, deterministic replay, and screenshot-based visual QA. The visual QA category must capture a frame and inspect pixel/color data or an image-difference/perceptual metric; non-zero dimensions alone do not qualify. This is a structural coverage gate, not proof that each test contains meaningful assertions or that the visual threshold is appropriate. The terminal Cargo result remains the evidence for the code that the project actually executes.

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
