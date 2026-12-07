# CRAI Game E2E Adapter SDK

This crate defines an engine-neutral evidence contract for CRAI's reusable Game E2E platform.

## Scope

- Engine adapters expose observed runtime state through `GameE2eAdapter`.
- Every evidence document is bound to an invocation `run_id` and exact project `git_head`.
- The SDK rejects missing categories, failed gameplay/physics assertions, incomplete multiplayer checks, non-deterministic replay hashes, malformed SHA-256 values, unsafe artifact paths, and invalid timeout values.
- The host runner remains responsible for process-tree containment, deadline enforcement, cancellation, artifact existence, screenshot decoding/diffing, and evidence persistence.

## Adapter integration

Add this crate as a path or Git dependency to an engine-specific adapter. The adapter should gather observations from the engine's test/runtime APIs and return `GameE2eEvidence`. It must copy the exact `RunIdentity` supplied by the host runner. It must never synthesize success for unavailable observations.

The current PowerShell project runner remains the external project execution harness. This SDK is independently testable and does not create or modify a game project.

## Validation

From this directory on Windows:

```powershell
cargo test --locked
cargo clippy --all-targets -- -D warnings
```

No Windows execution result is implied by adding this source.
