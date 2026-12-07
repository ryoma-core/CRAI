# CRAI Game E2E Adapter SDK

The reusable engine-neutral adapter contract lives in `game-e2e-sdk`.

## Responsibilities

- `RunIdentity` binds evidence to one runner invocation and an exact 40- or 64-character Git commit ID.
- `GameE2eAdapter` defines the engine adapter boundary. Adapters collect observations and must not synthesize success when data is unavailable.
- `GameE2eEvidence::validate` rejects stale provenance, missing startup/scene/gameplay/multiplayer/replay/physics/visual-QA categories, failed assertions, malformed or mismatched replay hashes, and unsafe artifact paths.
- The host runner remains responsible for process-tree containment, deadline enforcement, cancellation, verifying artifact existence and decoding, measuring screenshot differences, and preserving the final report.

## Current boundary

This is a platform SDK, not a real game implementation. No game project is created or modified. The existing `scripts/Test-CraiGameE2E.ps1` remains the project-owned runner and currently consumes its existing JSON evidence schema. The SDK uses a typed Rust representation of the same evidence concepts; a future engine adapter must map actual engine observations into this contract.

## Validation

The Windows acceptance runner includes SDK formatting, unit tests, and release compilation. Execute:

```powershell
cargo fmt --manifest-path .\game-e2e-sdk\Cargo.toml --all -- --check
cargo test --manifest-path .\game-e2e-sdk\Cargo.toml -- --nocapture
cargo build --manifest-path .\game-e2e-sdk\Cargo.toml --release
```

The SDK has not been Windows-verified merely by being committed.
