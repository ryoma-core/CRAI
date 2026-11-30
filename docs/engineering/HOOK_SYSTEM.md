# CRAI Hook System

## Purpose

The Hook System is the request orchestration and extension boundary around CRAI's
existing engines. It is additive: it does not replace Cognitive Core, Query Planner,
Retriever, DAG Scheduler, Multi-Agent execution, Evidence, or Cognitive Memory.

## Current implementation

`backend/src/hook_system.rs` contains the built-in Hook catalog and deterministic
request planner. `main.rs` resolves the hook plan after Cognitive Core has classified
the request and includes it in `CRAI_DYNAMIC_REASONING_PLAN` sent to the model.

Each planned invocation records:

- `hook_id`: stable built-in hook identifier
- `stage`: lifecycle point where the hook belongs
- `engine`: existing CRAI subsystem that owns execution
- `reason`: why the hook was selected
- `dispatch`: `existing_engine`, preserving current execution ownership
- `status`: `planned`, never a claim that the engine completed work

The plan also includes the catalog, intent, complexity, and parallel-review recommendation.

## Built-in hooks

| Hook | Existing engine | Selection |
|---|---|---|
| `request_context` | Cognitive Core | Every request |
| `intent_routing` | Cognitive Core | Every request after intent resolution |
| `knowledge_retrieval` | Retriever | Non-general intents |
| `response_generation` | Runtime Manager | Every request |
| `verification` | Evidence Envelope | When Cognitive Core requires verification |
| `project_workflow` | Studio Workflow | Project-scoped engineering or troubleshooting |
| `memory_context` | Cognitive Memory | Non-general intents |

## Execution contract

A hook plan is orchestration metadata, not proof of execution. The existing engine
continues to execute its current code path and remains responsible for errors,
cancellation, resource limits, permissions, evidence, and completion status.

Do not mark a planned hook as completed based on prompt injection or plan generation.
A future lifecycle-dispatch phase should emit start/result/failure events from the
actual engine call sites and persist those outcomes with correlation IDs.

## Next implementation stages

1. Lifecycle dispatch: typed events for request, retrieval, generation, tool, agent,
   verification, failure, and completion.
2. Handler registration: explicit built-in handlers with capability declarations,
   permissions, timeout, and cancellation policy.
3. Execution integration: move existing call-site boundaries behind handlers without
   duplicating or bypassing the engines.
4. External extensions: only after the in-process contract is stable, add versioned
   manifests, sandboxing, and permission-scoped external hooks.

External hooks must not receive unrestricted filesystem, network, database, or process
access. They should invoke narrowly scoped CRAI capabilities.

## Lifecycle dispatcher (in-process)

The request boundary dispatches three typed lifecycle events through a static
built-in handler registry:

- `request_received`
- `intent_resolved`
- `hook_plan_created`

The actual hybrid retrieval call site emits `retrieval_completed` after the
retriever returns. The primary chat runtime call site emits `generation_completed`
only after a successful HTTP response. These completion events carry the same
request correlation ID and bounded execution metadata (candidate count, vector
availability, runtime status). They are attached to retrieval-run metadata or the
response envelope.

All current handlers are synchronous, side-effect-free observers. A completion
receipt proves that the corresponding call site returned successfully; it does not
claim that agents, DAG execution, or semantic verification ran. Failure events and
instrumentation of those other engine boundaries remain future work.

The request planner exposes `parallel_review` and `dag_execution` as conditional
hook candidates. They are routing recommendations only and do not start agent or
DAG work from the chat path.


The primary chat runtime path also emits `generation_failed` for transport errors
and non-success HTTP responses. Failure receipts are returned with the API error
envelope and preserve the request correlation ID plus a bounded failure stage/status.
