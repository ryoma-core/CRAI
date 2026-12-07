# Six-Domain Completion Program

This workstream closes the six capability gaps agreed for CRAI. The implementation order is intentional: the engineering loop must produce trustworthy evidence before deeper semantic, agent, repair, retrieval, or performance work is accepted.

## Workstreams and exit gates

| Order | Workstream | Required outcome | Exit evidence |
|---:|---|---|---|
| 1 | Engineering E2E | Requirement → inspect → plan → patch → approve → execute checks → interpret evidence → recover | Windows acceptance report, project-owned E2E result where applicable, persisted run/task lineage, no unverified completion |
| 2 | Semantic Project Intelligence | Improve parser coverage, symbol resolution, dependency/call graph, CFG, data flow, taint, impact and slicing | Per-language fixtures, precision/recall report, unresolved/ambiguous references surfaced, Windows compiler cross-check where available |
| 3 | Multi-Agent Reliability | Distinct Reviewer/Tester judgments, bounded concurrency, evidence-backed disagreement and deterministic arbitration | Runtime identity proof, concurrency/failure tests, adversarial arbitration fixtures, independently adjudicated labels |
| 4 | Self-Repair Safety | Bounded repair attempts, semantic lineage, verification before success, guarded rollback and restart recovery | Fault-injection tests, duplicate/revert detection, rollback evidence, no retry after policy/cancel/timeout failures |
| 5 | Knowledge & Reasoning Quality | Retrieval and answer evidence completeness, temporal/graph correctness, contradiction and abstention behavior | Operator-provided evaluation cases and real user feedback, stable generation fingerprints, per-mode metrics; no mandatory Golden Dataset |
| 6 | Runtime Performance | Bounded queueing, resource-aware routing, predictable latency/throughput, memory-pressure recovery and soak stability | Windows workload reports with p50/p95/p99, throughput, error rate, CPU/RAM/VRAM, queue depth, and recovery behavior |

## Status vocabulary

- **Implemented**: source code exists.
- **Unit-tested**: deterministic tests pass.
- **Windows-verified**: a Windows workstation run produced a successful report for the current commit.
- **E2E-verified**: the real connected project/runtime completed the relevant workflow.
- **Complete**: all exit evidence for that workstream exists and known limitations are documented.

A source change or a passing unit test must never be promoted directly to E2E-verified or Complete.

## Current baseline

The repository already contains substantial foundations across all six workstreams. Remaining gaps are primarily integration and empirical verification:

- Engineering E2E: the backend has a supervised Agent/Task workflow and bounded Toolchain Jobs. Game E2E requires a project-owned tests/crai_e2e.rs containing all nine categories; structural presence is not proof of meaningful assertions.
- Semantic Project Intelligence: the cross-language index is parser-derived. Rust CFG/dataflow/taint/slicing are more developed, but compiler-grade resolution, full alias/heap modeling, macro expansion, trait dispatch, and broad cross-language semantic equivalence remain out of scope.
- Multi-Agent: distinct role prompts and evidence arbitration exist. Actual independent inference requires separate configured runtime endpoints/model identities; one shared llama.cpp server can serialize requests.
- Self-Repair: attempts and fingerprints are bounded and verification-aware. Semantic near-duplicate/reverted-edit detection and broader fault-injection coverage remain.
- Knowledge & Reasoning: BM25/ANN/Graph/Temporal/Symbol retrieval and answer evaluation exist. Confidence weights are not calibrated probabilities, and operator/user relevance labels are still required for empirical quality claims.
- Runtime Performance: resource budgeting, bounded admission, runtime profiles and Windows telemetry exist. Representative concurrent workloads, memory-pressure tests, failover soak tests and long-duration stability evidence remain.

## Windows acceptance runner

The current twelve-domain Windows acceptance runner supersedes the original six-domain backend-only baseline.

Run from the repository root:

    .\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1

This validates repository PowerShell syntax, backend formatting/tests/release build, Asset Agent formatting/tests/release build, and frontend lint/production build when frontend dependencies are already installed.

To install the locked frontend dependencies as part of the run:

    .\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1 -InstallFrontendDependencies

For a real game workspace, include its path:

    .\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1 -InstallFrontendDependencies -GameProjectPath 'D:\Path\To\Game'

The runner records the current Git HEAD, working-tree state, command exit codes, elapsed times, bounded output tails, and per-domain evidence boundaries. It reports PARTIAL when optional frontend dependencies or a real game workspace were not run. A successful backend or Asset Agent suite is not independent certification of every domain.

Runtime measurements are collected separately:

    .\scripts\Measure-CraiRuntimePerformance.ps1 -ModelId '<exact-model-id>' -QueriesFile '.\runtime-queries.txt'

The runtime benchmark currently measures sequential inference only. Concurrent load, VRAM pressure, failover soak, Blender/Bevy re-import, Windows filesystem/network sandboxing, browser E2E, and real gameplay E2E remain separate acceptance gates. The original Invoke-SixDomainAcceptance.ps1 remains available as a narrower backend-only baseline.
