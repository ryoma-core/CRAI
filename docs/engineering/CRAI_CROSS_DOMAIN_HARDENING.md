# CRAI 12-Area Engineering Status

**Platform baseline:** Windows 10/11 x64, Rust MSVC, NVIDIA CUDA, local llama.cpp, Blender, and Bevy.  
**Evidence rule:** source implementation, automated test coverage, and successful target-machine execution are separate states. No feature is marked runtime-verified without an actual Windows run.

| # | Area | Implemented foundations | Remaining engineering work |
|---:|---|---|---|
| 1 | Knowledge Intelligence | Entity identity keys, aliases, evidence-backed graph relations, temporal validity, confidence weighting, provenance-preserving traversal | Calibrate confidence, contradiction resolution, large-graph indexing and traversal benchmarks |
| 2 | Query & Reasoning | Query decomposition, adaptive top-K, BM25/ANN/Graph/Temporal/Symbol routing, evidence envelopes, deterministic checks | Multi-hop subgoal dependency planning, answer-level evidence completeness, retrieval/failure evaluation |
| 3 | Project Engineering | Parser-derived CFG, local data flow, heuristic taint, call index, interprocedural backward slicing, dependency and impact APIs | Points-to/heap/field analysis, borrow-aware aliasing, macro expansion, trait dispatch, compiler-grade semantics |
| 4 | DAG Scheduler | Persistent dispatch worker, leases, owner/epoch fencing, retries, resource-aware capacity, cycle detection, stale-run recovery | Multi-process stress, lease-expiry fault injection, fairness and starvation tests, deadlock telemetry |
| 5 | Multi-Agent | Architect/Developer/Reviewer/Tester roles, independent runtime identity checks, evidence validation, conflict consensus and arbitration | Windows process-level isolation, adversarial arbitration evaluation, disagreement calibration, model failure recovery |
| 6 | Cognitive Memory | Working/episodic/semantic/procedural hierarchy, provenance-gated promotion, deterministic consolidation, conflict links and retention scoring | Embedding-backed similarity, safe semantic merge, large-scale contradiction handling, longitudinal evaluation |
| 7 | Asset MCP | Paired Windows Agent, native folder picker, Blender interactive review, approval-gated jobs and authenticated command flow | Agent reconnect/upgrade E2E, desktop-session recovery, stronger Windows identity and sandbox controls |
| 8 | Asset Production | Job quotas, Job Objects, revisions, lineage, artifact hashes, QA/rework, promotion and GLB validation | AppContainer/restricted-token filesystem/network isolation, crash recovery, re-import verification and atomic revision rollback |
| 9 | Runtime Optimization | Runtime profiles, health probes, failover, lease-drained switching, KV-cache estimate, live VRAM input and context budgeting | Live per-process VRAM accounting, KV metadata validation, queue-aware routing, soak/failover tests under memory pressure |
| 10 | Game E2E | Blender structural QA, GLB validation, Bevy AssetServer load/spawn checks, animation and facial runtime harnesses | Gameplay assertions, deterministic replay, multiplayer session tests, physics validation and visual QA |
| 11 | Unified UI | Project trace, control-token-gated operations, bounded event playback, resource monitoring and runtime controls | Unified cross-domain timeline, filters, trace correlation, reproducible read-only replay and authorized rerun workflow |
| 12 | Cross-System Intelligence | Append-only SHA-256 event ledger, idempotent producer keys, causation links, evidence references and integrity verification | Durable projection checkpoints, incremental rebuild, producer reconciliation, global policy enforcement and evidence conflict handling |

## Windows-only execution policy

- Backend, Frontend, local generation, embedding, Asset Agent, Blender, Bevy, tests, telemetry, and CI target Windows.
- GitLab verification jobs require a Windows x64 shell runner tagged `windows`.
- The backend never executes generated code directly. Code compilation/execution checks remain unavailable until a Windows-native isolated sandbox is implemented and tested.
- Windows Job Objects enforce process-tree and resource limits; they are not filesystem/network isolation.
- Historical non-Windows test records are not current runtime requirements or verification evidence.

## Verification state

The repository has received source changes, but the latest commits use `[skip ci]`. Therefore the Windows CI pipeline, Rust tests, frontend build, CUDA inference, Blender workflows, and Bevy E2E are **not yet verified at the current HEAD**. Run `.\test.ps1` on the Windows workstation and require a successful Windows GitLab Runner pipeline before closing the remaining work.
