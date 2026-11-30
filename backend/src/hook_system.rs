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
        description: "Attach relevant persistent cognitive context where the chat path supports it.",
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
    let project_work = matches!(intent, "code_engineering" | "troubleshooting")
        && has_project_context;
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
