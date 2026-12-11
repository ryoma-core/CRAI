//! Request Hook registry and deterministic hook planning.
//!
//! Hooks are extension points around the existing CRAI engines. This first
//! integration resolves the applicable hooks and records their intended
//! dispatch targets; it deliberately does not pretend that a planned hook
//! has completed work. Existing engines remain the execution owners.

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HookStage {
    RequestReceived,
    IntentResolved,
    BeforeRetrieval,
    BeforeGeneration,
    VerificationRecommended,
    ProjectWorkflow,
    MemoryContext,
    ParallelReview,
    DagExecution,
}

impl HookStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::RequestReceived => "on_request_received",
            Self::IntentResolved => "on_intent_resolved",
            Self::BeforeRetrieval => "before_retrieval",
            Self::BeforeGeneration => "before_generation",
            Self::VerificationRecommended => "on_verification_recommended",
            Self::ProjectWorkflow => "on_project_workflow",
            Self::MemoryContext => "on_memory_context",
            Self::ParallelReview => "on_parallel_review_recommended",
            Self::DagExecution => "on_dag_execution_recommended",
        }
    }
}

#[derive(Clone, Copy)]
struct HookDescriptor {
    id: &'static str,
    stage: HookStage,
    engine: &'static str,
    description: &'static str,
}

const HOOKS: &[HookDescriptor] = &[
    HookDescriptor {
        id: "request_context",
        stage: HookStage::RequestReceived,
        engine: "cognitive_core",
        description: "Capture request context before intent-specific orchestration.",
    },
    HookDescriptor {
        id: "intent_routing",
        stage: HookStage::IntentResolved,
        engine: "cognitive_core",
        description: "Bind the resolved intent to the existing reasoning and response plans.",
    },
    HookDescriptor {
        id: "knowledge_retrieval",
        stage: HookStage::BeforeRetrieval,
        engine: "retriever",
        description: "Use the existing hybrid retrieval pipeline when knowledge is relevant.",
    },
    HookDescriptor {
        id: "response_generation",
        stage: HookStage::BeforeGeneration,
        engine: "runtime_manager",
        description: "Prepare the selected response policy and model runtime.",
    },
    HookDescriptor {
        id: "verification",
        stage: HookStage::VerificationRecommended,
        engine: "evidence_envelope",
        description: "Require evidence-aware verification for non-trivial task intents.",
    },
    HookDescriptor {
        id: "project_workflow",
        stage: HookStage::ProjectWorkflow,
        engine: "studio_workflow",
        description: "Connect project-scoped requests to existing project and DAG workflows.",
    },
    HookDescriptor {
        id: "memory_context",
        stage: HookStage::MemoryContext,
        engine: "cognitive_memory",
        description:
            "Attach relevant persistent cognitive context where the chat path supports it.",
    },
    HookDescriptor {
        id: "parallel_review",
        stage: HookStage::ParallelReview,
        engine: "agent_execution",
        description: "Recommend independent reviewer or tester work for complex requests.",
    },
    HookDescriptor {
        id: "dag_execution",
        stage: HookStage::DagExecution,
        engine: "studio_workflow",
        description:
            "Route project-scoped multi-step engineering work toward persistent DAG execution.",
    },
];

/// Resolve the hook chain for one request without changing existing engine
/// execution semantics. Output is safe to attach to reasoning metadata.
pub fn plan_request(
    intent: &str,
    complexity: u8,
    verification_required: bool,
    parallel_review_recommended: bool,
    has_project_context: bool,
) -> Value {
    let knowledge_relevant = !matches!(intent, "general_conversation");
    let project_work =
        matches!(intent, "code_engineering" | "troubleshooting") && has_project_context;
    let memory_relevant = !matches!(intent, "general_conversation");

    let selected: Vec<(&HookDescriptor, &'static str)> = HOOKS
        .iter()
        .filter_map(|hook| {
            let reason = match hook.id {
                "request_context" => Some("every request enters through the hook boundary"),
                "intent_routing" => Some("intent has been resolved by Cognitive Core"),
                "knowledge_retrieval" if knowledge_relevant => {
                    Some("request intent can benefit from retrieved evidence")
                }
                "response_generation" => Some("all requests require a response policy"),
                "verification" if verification_required => {
                    Some("Cognitive Core marks this intent as verification-relevant")
                }
                "project_workflow" if project_work => {
                    Some("project context and an engineering or diagnostic intent are present")
                }
                "memory_context" if memory_relevant => {
                    Some("non-trivial requests may use relevant persistent experience")
                }
                "parallel_review" if parallel_review_recommended => {
                    Some("Cognitive Core recommends independent parallel review")
                }
                "dag_execution" if project_work && complexity >= 3 => {
                    Some("complex project work is a candidate for persistent DAG execution")
                }
                _ => None,
            }?;
            Some((hook, reason))
        })
        .collect();

    let invocations: Vec<Value> = selected
        .iter()
        .map(|(hook, reason)| {
            json!({
                "hook_id": hook.id,
                "stage": hook.stage.as_str(),
                "engine": hook.engine,
                "reason": reason,
                "dispatch": "existing_engine",
                "status": "planned"
            })
        })
        .collect();

    let selected_count = invocations.len();
    json!({
        "schema": "crai-hook-plan/1.0.0",
        "registry": "builtin",
        "intent": intent,
        "complexity": complexity,
        "parallel_review_recommended": parallel_review_recommended,
        "selected_hooks": invocations,
        "selected_count": selected_count,
        "execution_contract": "A planned hook is not proof of execution. The named existing engine remains responsible for performing and reporting its work.",
        "available_hooks": HOOKS.iter().map(|hook| json!({
            "hook_id": hook.id,
            "stage": hook.stage.as_str(),
            "engine": hook.engine,
            "description": hook.description
        })).collect::<Vec<_>>()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected_ids(plan: &Value) -> Vec<String> {
        plan["selected_hooks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|hook| hook["hook_id"].as_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn simple_conversation_uses_minimal_hook_chain() {
        let plan = plan_request("general_conversation", 0, false, false, false);
        let ids = selected_ids(&plan);
        assert!(ids.contains(&"request_context".to_string()));
        assert!(ids.contains(&"intent_routing".to_string()));
        assert!(ids.contains(&"response_generation".to_string()));
        assert!(!ids.contains(&"knowledge_retrieval".to_string()));
        assert!(!ids.contains(&"verification".to_string()));
        assert!(!ids.contains(&"memory_context".to_string()));
    }

    #[test]
    fn project_code_request_composes_engineering_hooks() {
        let plan = plan_request("code_engineering", 4, true, true, true);
        let ids = selected_ids(&plan);
        for expected in [
            "request_context",
            "intent_routing",
            "knowledge_retrieval",
            "response_generation",
            "verification",
            "project_workflow",
            "memory_context",
        ] {
            assert!(ids.iter().any(|id| id == expected), "missing {expected}");
        }
        assert_eq!(plan["schema"], "crai-hook-plan/1.0.0");
    }

    #[test]
    fn project_hook_is_not_selected_without_project_context() {
        let plan = plan_request("code_engineering", 2, true, false, false);
        assert!(!selected_ids(&plan).contains(&"project_workflow".to_string()));
    }

    #[test]
    fn planned_status_never_claims_execution() {
        let plan = plan_request("troubleshooting", 3, true, false, true);
        for hook in plan["selected_hooks"].as_array().unwrap() {
            assert_eq!(hook["status"], "planned");
            assert_eq!(hook["dispatch"], "existing_engine");
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LifecycleEventKind {
    RequestReceived,
    IntentResolved,
    HookPlanCreated,
    RetrievalCompleted,
    GenerationCompleted,
    GenerationFailed,
}

impl LifecycleEventKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::RequestReceived => "request_received",
            Self::IntentResolved => "intent_resolved",
            Self::HookPlanCreated => "hook_plan_created",
            Self::RetrievalCompleted => "retrieval_completed",
            Self::GenerationCompleted => "generation_completed",
            Self::GenerationFailed => "generation_failed",
        }
    }
}

struct LifecycleEvent {
    id: String,
    kind: LifecycleEventKind,
    intent: String,
    has_project_context: bool,
    selected_hook_count: usize,
    details: Value,
}

type LifecycleCallback = fn(&LifecycleEvent) -> Value;

struct LifecycleHandler {
    id: &'static str,
    listens_to: LifecycleEventKind,
    callback: LifecycleCallback,
}

fn observe_request_received(event: &LifecycleEvent) -> Value {
    json!({
        "request_id": event.id,
        "intent": event.intent,
        "project_scoped": event.has_project_context,
        "status": "observed"
    })
}

fn observe_intent_resolved(event: &LifecycleEvent) -> Value {
    json!({
        "request_id": event.id,
        "resolved_intent": event.intent,
        "status": "observed"
    })
}

fn observe_hook_plan_created(event: &LifecycleEvent) -> Value {
    json!({
        "request_id": event.id,
        "selected_hook_count": event.selected_hook_count,
        "status": "observed"
    })
}

fn observe_engine_event(event: &LifecycleEvent) -> Value {
    json!({
        "request_id": event.id,
        "details": event.details,
        "status": "observed"
    })
}

const LIFECYCLE_HANDLERS: &[LifecycleHandler] = &[
    LifecycleHandler {
        id: "request_boundary_observer",
        listens_to: LifecycleEventKind::RequestReceived,
        callback: observe_request_received,
    },
    LifecycleHandler {
        id: "intent_boundary_observer",
        listens_to: LifecycleEventKind::IntentResolved,
        callback: observe_intent_resolved,
    },
    LifecycleHandler {
        id: "hook_plan_observer",
        listens_to: LifecycleEventKind::HookPlanCreated,
        callback: observe_hook_plan_created,
    },
    LifecycleHandler {
        id: "retrieval_completion_observer",
        listens_to: LifecycleEventKind::RetrievalCompleted,
        callback: observe_engine_event,
    },
    LifecycleHandler {
        id: "generation_completion_observer",
        listens_to: LifecycleEventKind::GenerationCompleted,
        callback: observe_engine_event,
    },
    LifecycleHandler {
        id: "generation_failure_observer",
        listens_to: LifecycleEventKind::GenerationFailed,
        callback: observe_engine_event,
    },
];

/// Dispatch a lifecycle event from an actual engine completion boundary.
/// The caller must invoke this only after the engine has returned successfully.
pub fn dispatch_engine_event(
    request_id: &str,
    event_name: &str,
    intent: &str,
    details: Value,
) -> Value {
    let kind = match event_name {
        "retrieval_completed" => LifecycleEventKind::RetrievalCompleted,
        "generation_completed" => LifecycleEventKind::GenerationCompleted,
        "generation_failed" => LifecycleEventKind::GenerationFailed,
        _ => {
            return json!({
                "status": "rejected",
                "reason": "unsupported_lifecycle_event",
                "event": event_name
            })
        }
    };
    let event = LifecycleEvent {
        id: request_id.to_owned(),
        kind,
        intent: intent.to_owned(),
        has_project_context: false,
        selected_hook_count: 0,
        details,
    };
    let receipts = LIFECYCLE_HANDLERS
        .iter()
        .filter(|handler| handler.listens_to == event.kind)
        .map(|handler| {
            json!({
                "handler_id": handler.id,
                "event": event.kind.as_str(),
                "receipt": (handler.callback)(&event)
            })
        })
        .collect::<Vec<_>>();
    let receipt_count = receipts.len();
    json!({
        "event": event.kind.as_str(),
        "request_id": request_id,
        "receipts": receipts,
        "receipt_count": receipt_count
    })
}

/// Dispatch built-in lifecycle observers for the request planning boundary.
/// The caller supplies the canonical Parent Execution ID after request/lease
/// validation; lifecycle receipts must not mint a competing request identity.
/// These handlers are intentionally side-effect-free; engine execution remains
/// owned by the existing subsystem call sites.
pub fn dispatch_request_lifecycle(
    request_id: &str,
    intent: &str,
    has_project_context: bool,
    hook_plan: &Value,
) -> Value {
    let request_id = request_id.to_owned();
    let selected_hook_count = hook_plan["selected_count"].as_u64().unwrap_or(0) as usize;
    let events = [
        LifecycleEvent {
            id: request_id.clone(),
            kind: LifecycleEventKind::RequestReceived,
            intent: intent.to_owned(),
            has_project_context,
            selected_hook_count: 0,
            details: json!({}),
        },
        LifecycleEvent {
            id: request_id.clone(),
            kind: LifecycleEventKind::IntentResolved,
            intent: intent.to_owned(),
            has_project_context,
            selected_hook_count: 0,
            details: json!({}),
        },
        LifecycleEvent {
            id: request_id.clone(),
            kind: LifecycleEventKind::HookPlanCreated,
            intent: intent.to_owned(),
            has_project_context,
            selected_hook_count,
            details: json!({}),
        },
    ];

    let mut receipts = Vec::new();
    for event in &events {
        for handler in LIFECYCLE_HANDLERS
            .iter()
            .filter(|handler| handler.listens_to == event.kind)
        {
            receipts.push(json!({
                "handler_id": handler.id,
                "event": event.kind.as_str(),
                "receipt": (handler.callback)(event)
            }));
        }
    }

    let receipt_count = receipts.len();
    json!({
        "schema": "crai-hook-lifecycle/1.0.0",
        "request_id": request_id,
        "dispatch_mode": "synchronous_observer",
        "side_effects": false,
        "receipts": receipts,
        "receipt_count": receipt_count
    })
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn lifecycle_dispatch_emits_one_receipt_per_registered_event_handler() {
        let plan = plan_request("code_engineering", 4, true, true, true);
        let dispatch = dispatch_request_lifecycle(
            "parent-hook-1",
            "code_engineering",
            true,
            &plan,
        );
        assert_eq!(dispatch["schema"], "crai-hook-lifecycle/1.0.0");
        assert_eq!(dispatch["dispatch_mode"], "synchronous_observer");
        assert_eq!(dispatch["side_effects"], false);
        assert_eq!(dispatch["receipt_count"], 3);
        let receipts = dispatch["receipts"].as_array().unwrap();
        assert_eq!(receipts.len(), 3);
        assert_eq!(receipts[0]["event"], "request_received");
        assert_eq!(receipts[1]["event"], "intent_resolved");
        assert_eq!(receipts[2]["event"], "hook_plan_created");
    }

    #[test]
    fn lifecycle_receipts_share_request_correlation_id() {
        let plan = plan_request("knowledge_lookup", 1, false, false, false);
        let dispatch = dispatch_request_lifecycle(
            "parent-knowledge-1",
            "knowledge_lookup",
            false,
            &plan,
        );
        let request_id = dispatch["request_id"].as_str().unwrap();
        assert_eq!(request_id, "parent-knowledge-1");
        for receipt in dispatch["receipts"].as_array().unwrap() {
            assert_eq!(receipt["receipt"]["request_id"], request_id);
            assert_eq!(receipt["receipt"]["status"], "observed");
        }
    }

    #[test]
    fn dag_and_parallel_review_are_conditional_recommendations() {
        let plan = plan_request("code_engineering", 4, true, true, true);
        let ids = plan["selected_hooks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|hook| hook["hook_id"].as_str())
            .collect::<Vec<_>>();
        assert!(ids.contains(&"parallel_review"));
        assert!(ids.contains(&"dag_execution"));

        let simple = plan_request("code_engineering", 1, false, false, true);
        let simple_ids = simple["selected_hooks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|hook| hook["hook_id"].as_str())
            .collect::<Vec<_>>();
        assert!(!simple_ids.contains(&"parallel_review"));
        assert!(!simple_ids.contains(&"dag_execution"));
    }
}

#[cfg(test)]
mod engine_completion_tests {
    use super::*;

    #[test]
    fn engine_completion_events_are_dispatched_only_for_supported_boundaries() {
        let retrieval = dispatch_engine_event(
            "request-1",
            "retrieval_completed",
            "knowledge_lookup",
            json!({"candidate_count": 7, "vector_channel_available": true}),
        );
        assert_eq!(retrieval["event"], "retrieval_completed");
        assert_eq!(retrieval["receipt_count"], 1);
        assert_eq!(
            retrieval["receipts"][0]["receipt"]["details"]["candidate_count"],
            7
        );

        let generation = dispatch_engine_event(
            "request-1",
            "generation_completed",
            "knowledge_lookup",
            json!({"runtime_status": 200, "response_received": true}),
        );
        assert_eq!(generation["event"], "generation_completed");
        assert_eq!(generation["receipt_count"], 1);

        let unsupported =
            dispatch_engine_event("request-1", "agent_started", "code_engineering", json!({}));
        assert_eq!(unsupported["status"], "rejected");
    }
}

#[cfg(test)]
mod engine_failure_tests {
    use super::*;

    #[test]
    fn generation_failure_events_preserve_failure_stage_and_correlation() {
        let event = dispatch_engine_event(
            "request-failed-1",
            "generation_failed",
            "code_engineering",
            json!({"failure_stage": "runtime_transport"}),
        );
        assert_eq!(event["event"], "generation_failed");
        assert_eq!(event["request_id"], "request-failed-1");
        assert_eq!(
            event["receipts"][0]["receipt"]["details"]["failure_stage"],
            "runtime_transport"
        );
    }
}
