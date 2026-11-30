use crate::response_planner::ResponsePlan;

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

#[derive(Debug, Clone)]
pub struct CognitivePlan {
    pub intent: TaskIntent,
    pub response: ResponsePlan,
    /// Preserve the current retrieval behavior until retrieval evaluation
    /// establishes a better per-intent candidate budget.
    pub retrieval_top_k: usize,
}

impl CognitivePlan {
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
            intent,
            response: ResponsePlan::from_question(question),
            retrieval_top_k,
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
        let plan = CognitivePlan::from_question("Linux 커널 메모리 구조를 분석해 줘");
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
    fn preserves_existing_response_planning() {
        let plan = CognitivePlan::from_question("Rust Ownership을 설명해 줘.");
        assert_eq!(plan.response.max_tokens, 24_576);
        assert_eq!(plan.retrieval_top_k, 16);
    }
}
