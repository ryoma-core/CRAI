use crate::response_planner::ResponsePlan;
use serde_json::{json, Value};

/// A deterministic, first-stage interpretation of a user request.
///
/// This is deliberately a lightweight orchestration boundary. It does not
/// claim semantic understanding or perform LLM-based query decomposition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskIntent {
    Troubleshooting,
    CodeEngineering,
    TechnicalAnalysis,
    KnowledgeLookup,
    GeneralConversation,
}

impl TaskIntent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Troubleshooting => "troubleshooting",
            Self::CodeEngineering => "code_engineering",
            Self::TechnicalAnalysis => "technical_analysis",
            Self::KnowledgeLookup => "knowledge_lookup",
            Self::GeneralConversation => "general_conversation",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "troubleshooting" => Some(Self::Troubleshooting),
            "code_engineering" => Some(Self::CodeEngineering),
            "technical_analysis" => Some(Self::TechnicalAnalysis),
            "knowledge_lookup" => Some(Self::KnowledgeLookup),
            "general_conversation" => Some(Self::GeneralConversation),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningStep {
    pub id: &'static str,
    pub purpose: &'static str,
    pub depends_on: &'static [&'static str],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicReasoningPlan {
    pub mode: &'static str,
    pub complexity: u8,
    pub verification_required: bool,
    pub recommended_parallel_review: bool,
    pub steps: Vec<ReasoningStep>,
}

impl DynamicReasoningPlan {
    pub fn from_question(question: &str, intent: TaskIntent) -> Self {
        let normalized = question.to_lowercase();
        let explicit_items = question
            .lines()
            .filter(|line| {
                let line = line.trim();
                line.starts_with("- ")
                    || line.starts_with("* ")
                    || line.starts_with("• ")
                    || line.chars().take_while(|c| c.is_ascii_digit()).count() > 0
            })
            .count();
        let diagnostic = ["root cause", "왜", "원인", "장애", "오류", "troubleshoot"]
            .iter()
            .any(|term| normalized.contains(term));
        let complexity = (question.chars().count() > 180) as u8
            + (question.chars().count() > 500) as u8
            + (explicit_items >= 2) as u8
            + (diagnostic as u8)
            + matches!(
                intent,
                TaskIntent::CodeEngineering | TaskIntent::TechnicalAnalysis
            ) as u8;
        let mode = if complexity == 0
            && matches!(
                intent,
                TaskIntent::GeneralConversation | TaskIntent::KnowledgeLookup
            ) {
            "direct"
        } else if diagnostic || intent == TaskIntent::Troubleshooting {
            "diagnostic"
        } else if explicit_items >= 2 || complexity >= 3 {
            "decomposed"
        } else {
            "guided"
        };
        let steps = match intent {
            TaskIntent::Troubleshooting => vec![
                ReasoningStep {
                    id: "collect_evidence",
                    purpose: "Collect symptoms, logs, environment, and reproducible observations.",
                    depends_on: &[],
                },
                ReasoningStep {
                    id: "form_hypotheses",
                    purpose: "Generate competing root-cause hypotheses tied to evidence.",
                    depends_on: &["collect_evidence"],
                },
                ReasoningStep {
                    id: "test_hypotheses",
                    purpose: "Select low-risk checks that discriminate between hypotheses.",
                    depends_on: &["form_hypotheses"],
                },
                ReasoningStep {
                    id: "verify_resolution",
                    purpose: "Require observable evidence before declaring resolution.",
                    depends_on: &["test_hypotheses"],
                },
            ],
            TaskIntent::CodeEngineering => vec![
                ReasoningStep {
                    id: "inspect_context",
                    purpose: "Inspect project files, constraints, and existing implementation.",
                    depends_on: &[],
                },
                ReasoningStep {
                    id: "analyze_impact",
                    purpose: "Analyze dependencies, data flow, and affected symbols.",
                    depends_on: &["inspect_context"],
                },
                ReasoningStep {
                    id: "plan_change",
                    purpose: "Define a bounded patch and acceptance criteria.",
                    depends_on: &["analyze_impact"],
                },
                ReasoningStep {
                    id: "verify_change",
                    purpose: "Run compiler, tests, and independent review where available.",
                    depends_on: &["plan_change"],
                },
            ],
            TaskIntent::TechnicalAnalysis => vec![
                ReasoningStep {
                    id: "retrieve_evidence",
                    purpose: "Retrieve relevant primary sources and implementation evidence.",
                    depends_on: &[],
                },
                ReasoningStep {
                    id: "decompose",
                    purpose: "Separate mechanisms, assumptions, and competing explanations.",
                    depends_on: &["retrieve_evidence"],
                },
                ReasoningStep {
                    id: "verify_claims",
                    purpose: "Check each material claim against its evidence and scope.",
                    depends_on: &["decompose"],
                },
                ReasoningStep {
                    id: "synthesize",
                    purpose: "Present conclusions, uncertainty, and reproducible checks.",
                    depends_on: &["verify_claims"],
                },
            ],
            TaskIntent::KnowledgeLookup => vec![
                ReasoningStep {
                    id: "retrieve_evidence",
                    purpose: "Retrieve the smallest relevant evidence set.",
                    depends_on: &[],
                },
                ReasoningStep {
                    id: "verify_claims",
                    purpose: "Validate source applicability and claim support.",
                    depends_on: &["retrieve_evidence"],
                },
            ],
            TaskIntent::GeneralConversation => vec![ReasoningStep {
                id: "respond",
                purpose: "Answer directly without unnecessary tool or agent work.",
                depends_on: &[],
            }],
        };
        Self {
            mode,
            complexity,
            verification_required: !matches!(intent, TaskIntent::GeneralConversation),
            recommended_parallel_review: complexity >= 3
                && !matches!(intent, TaskIntent::GeneralConversation),
            steps,
        }
    }

    pub fn as_json(&self) -> Value {
        json!({
            "mode":self.mode,
            "complexity":self.complexity,
            "verification_required":self.verification_required,
            "recommended_parallel_review":self.recommended_parallel_review,
            "steps":self.steps.iter().map(|step| json!({
                "id":step.id,"purpose":step.purpose,"depends_on":step.depends_on
            })).collect::<Vec<_>>(),
            "scope":"deterministic orchestration guidance; it does not claim every suggested step was executed"
        })
    }
}

#[derive(Debug, Clone)]
pub struct CognitivePlan {
    /// Canonical request identity shared with downstream execution stages.
    pub parent_execution_id: Option<String>,
    pub intent: TaskIntent,
    pub response: ResponsePlan,
    /// Preserve the current retrieval behavior until retrieval evaluation
    /// establishes a better per-intent candidate budget.
    pub retrieval_top_k: usize,
    pub reasoning: DynamicReasoningPlan,
}

impl CognitivePlan {
    pub fn with_parent_execution_id(mut self, parent_execution_id: String) -> Self {
        self.parent_execution_id = Some(parent_execution_id);
        self
    }

    pub fn from_question(question: &str) -> Self {
        let normalized = question.to_lowercase();

        let troubleshooting_terms = [
            "오류",
            "에러",
            "장애",
            "실패",
            "문제 해결",
            "원인 분석",
            "troubleshoot",
            "error",
            "exception",
            "failed",
            "failure",
            "crash",
        ];
        let code_terms = [
            "코드 수정",
            "코드 작성",
            "구현해",
            "구현 방법",
            "리팩터링",
            "리팩토링",
            "함수 작성",
            "코드 분석",
            "implement",
            "refactor",
            "write code",
        ];
        let technical_terms = [
            "아키텍처",
            "내부 동작",
            "원리",
            "구조",
            "메모리",
            "동시성",
            "성능",
            "architecture",
            "internals",
            "memory",
            "concurrency",
            "performance",
        ];
        let knowledge_terms = [
            "설명해",
            "알려줘",
            "무엇인가",
            "무엇이야",
            "차이점",
            "비교",
            "explain",
            "what is",
            "difference",
            "compare",
        ];

        let contains_any = |terms: &[&str]| terms.iter().any(|term| normalized.contains(term));

        let intent = if contains_any(&troubleshooting_terms) {
            TaskIntent::Troubleshooting
        } else if contains_any(&code_terms) {
            TaskIntent::CodeEngineering
        } else if contains_any(&technical_terms) {
            TaskIntent::TechnicalAnalysis
        } else if contains_any(&knowledge_terms) {
            TaskIntent::KnowledgeLookup
        } else {
            TaskIntent::GeneralConversation
        };

        // Initial intent-aware candidate budgets. These control retrieval
        // breadth, not answer length. Keep the policy explicit and covered by
        // tests so evaluation can compare it against the same operator-provided relevance dataset.
        let retrieval_top_k = match intent {
            TaskIntent::Troubleshooting => 32,
            TaskIntent::CodeEngineering => 28,
            TaskIntent::TechnicalAnalysis => 24,
            TaskIntent::KnowledgeLookup => 16,
            TaskIntent::GeneralConversation => 8,
        };

        Self {
            parent_execution_id: None,
            intent,
            response: ResponsePlan::from_question(question),
            retrieval_top_k,
            reasoning: DynamicReasoningPlan::from_question(question, intent),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_string_round_trips_for_policy_metadata() {
        for intent in [
            TaskIntent::Troubleshooting,
            TaskIntent::CodeEngineering,
            TaskIntent::TechnicalAnalysis,
            TaskIntent::KnowledgeLookup,
            TaskIntent::GeneralConversation,
        ] {
            assert_eq!(TaskIntent::from_str(intent.as_str()), Some(intent));
        }
        assert_eq!(TaskIntent::from_str("unknown"), None);
    }

    #[test]
    fn classifies_troubleshooting_requests() {
        let plan = CognitivePlan::from_question("Windows 서비스 오류 원인을 분석해 줘");
        assert_eq!(plan.intent, TaskIntent::Troubleshooting);
    }

    #[test]
    fn classifies_code_engineering_requests() {
        let plan = CognitivePlan::from_question("Rust 함수 구현해 줘");
        assert_eq!(plan.intent, TaskIntent::CodeEngineering);
    }

    #[test]
    fn classifies_technical_analysis_requests() {
        let plan = CognitivePlan::from_question("Windows 커널 메모리 구조를 분석해 줘");
        assert_eq!(plan.intent, TaskIntent::TechnicalAnalysis);
    }

    #[test]
    fn classifies_knowledge_lookup_requests() {
        let plan = CognitivePlan::from_question("BM25가 무엇이야?");
        assert_eq!(plan.intent, TaskIntent::KnowledgeLookup);
    }

    #[test]
    fn retrieval_budget_prioritizes_diagnostic_and_code_tasks() {
        let troubleshooting = CognitivePlan::from_question("Windows 서비스 오류 원인을 분석해 줘");
        let code = CognitivePlan::from_question("Rust 함수 구현해 줘");
        let lookup = CognitivePlan::from_question("BM25가 무엇이야?");
        let general = CognitivePlan::from_question("안녕");

        assert_eq!(troubleshooting.retrieval_top_k, 32);
        assert_eq!(code.retrieval_top_k, 28);
        assert_eq!(lookup.retrieval_top_k, 16);
        assert_eq!(general.retrieval_top_k, 8);
    }

    #[test]
    fn dynamic_reasoning_plan_uses_diagnostic_steps_for_incident_requests() {
        let plan = CognitivePlan::from_question("Windows 장애 원인을 분석하고 검증해 줘");
        assert_eq!(plan.reasoning.mode, "diagnostic");
        assert!(plan
            .reasoning
            .steps
            .iter()
            .any(|step| step.id == "test_hypotheses"));
        assert!(plan.reasoning.verification_required);
    }

    #[test]
    fn dynamic_reasoning_plan_keeps_simple_chat_direct() {
        let plan = CognitivePlan::from_question("안녕");
        assert_eq!(plan.reasoning.mode, "direct");
        assert_eq!(plan.reasoning.steps.len(), 1);
        assert!(!plan.reasoning.recommended_parallel_review);
    }

    #[test]
    fn dynamic_reasoning_plan_recommends_review_for_complex_code_work() {
        let plan = CognitivePlan::from_question("Rust 코드 구현해 줘. 이번 작업은 기존 아키텍처를 유지하면서 각 모듈의 의존성과 데이터 흐름을 분석하고, 변경 영향 범위를 확인한 뒤 독립적인 테스트와 검증 절차를 설계해야 해. 모든 근거와 제한 사항, 회귀 위험도 평가 결과도 기록해 줘.\n- Data Flow\n- Taint Analysis\n- Program Slicing");
        assert!(plan.reasoning.recommended_parallel_review);
        assert_eq!(plan.reasoning.mode, "decomposed");
    }

    #[test]
    fn preserves_existing_response_planning() {
        let plan = CognitivePlan::from_question("Rust Ownership을 설명해 줘.");
        assert_eq!(plan.response.max_tokens, u64::MAX);
        assert_eq!(plan.retrieval_top_k, 16);
    }
}

#[cfg(test)]
mod parent_execution_id_tests {
    use super::*;

    #[test]
    fn cognitive_plan_retains_the_canonical_parent_execution_id() {
        let plan = CognitivePlan::from_question("Explain the retrieval pipeline")
            .with_parent_execution_id("parent-cognitive-1".to_owned());
        assert_eq!(
            plan.parent_execution_id.as_deref(),
            Some("parent-cognitive-1")
        );
    }
}
