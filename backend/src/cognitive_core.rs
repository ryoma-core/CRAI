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

        Self {
            intent,
            response: ResponsePlan::from_question(question),
            retrieval_top_k: 20,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn preserves_existing_response_planning() {
        let plan = CognitivePlan::from_question("Rust Ownership을 설명해 줘.");
        assert_eq!(plan.response.max_tokens, ResponsePlan::from_question("Rust Ownership을 설명해 줘.").max_tokens);
        assert_eq!(plan.retrieval_top_k, 20);
    }
}
