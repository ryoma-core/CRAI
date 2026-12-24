use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseMode {
    Simple,
    Technical,
    DeepAnalysis,
    LongDocument,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponsePlan {
    pub mode: ResponseMode,
    pub max_tokens: u64,
    pub require_structure: bool,
    pub require_completeness_check: bool,
}

impl ResponsePlan {
    pub fn from_question(question: &str) -> Self {
        let q = question.to_lowercase();

        let long_keywords = [
            "상세 설계 문서",
            "전체 구현",
            "개발 계획",
            "기술 문서 작성",
            "전체 아키텍처",
            "complete implementation",
            "full architecture",
        ];

        let deep_keywords = [
            "심층 분석",
            "내부 동작",
            "아키텍처",
            "설계 분석",
            "비교 분석",
            "원리까지",
            "deep analysis",
            "internals",
            "객관적으로 평가",
            "객관적인 근거",
            "비판적으로 평가",
            "구체적으로 지적",
            "코드 품질",
            "코드 수준",
            "설계 수준",
            "기술 역량",
            "시니어",
            "code quality",
            "senior engineer",
            "프로젝트 구조",
            "디렉터리 구조",
            "파일 트리",
            "http api",
            "api 목록",
            "라우트 정의",
            "실제 코드",
            "구현 여부",
            "websocket",
            "tokio",
            "비동기 작업",
            "호출 관계",
        ];

        let technical_keywords = [
            "rust",
            "c++",
            "windows internals",
            "borrow checker",
            "ownership",
            "memory",
            "kernel",
            "컴파일러",
            "시스템 프로그래밍",
            "코드 분석",
            "오류 원인",
        ];

        let numbered_sections = question
            .lines()
            .filter(|line| {
                let line = line.trim_start();

                (1..=10).any(|n| line.starts_with(&format!("{n}.")))
            })
            .count();

        let (mode, max_tokens) = if long_keywords.iter().any(|k| q.contains(k)) {
            (ResponseMode::LongDocument, u64::MAX)
        } else if deep_keywords.iter().any(|k| q.contains(k)) || numbered_sections >= 4 {
            (ResponseMode::DeepAnalysis, u64::MAX)
        } else if technical_keywords.iter().any(|k| q.contains(k)) {
            (ResponseMode::Technical, u64::MAX)
        } else {
            (ResponseMode::Simple, u64::MAX)
        };

        Self {
            mode,
            max_tokens,
            require_structure: mode != ResponseMode::Simple,
            require_completeness_check: matches!(
                mode,
                ResponseMode::DeepAnalysis | ResponseMode::LongDocument
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_question() {
        let plan = ResponsePlan::from_question("오늘 날씨가 어때?");
        assert_eq!(plan.mode, ResponseMode::Simple);
        assert_eq!(plan.max_tokens, u64::MAX);
    }

    #[test]
    fn technical_question() {
        let plan = ResponsePlan::from_question("Rust Ownership을 설명해 줘.");
        assert_eq!(plan.mode, ResponseMode::Technical);
        assert_eq!(plan.max_tokens, u64::MAX);
    }

    #[test]
    fn deep_analysis_question() {
        let plan = ResponsePlan::from_question("Borrow Checker를 심층 분석해 줘.");
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
        assert_eq!(plan.max_tokens, u64::MAX);
    }

    #[test]
    fn numbered_request() {
        let plan = ResponsePlan::from_question(
            "다음을 분석해 줘.\n1. Ownership\n2. Borrowing\n3. Lifetime\n4. NLL",
        );
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
    }

    #[test]
    fn objective_senior_engineer_assessment_uses_deep_analysis_budget() {
        let plan = ResponsePlan::from_question(
            "내 코드가 시니어 시스템 소프트웨어 엔지니어 수준인지 객관적인 근거로 평가하고 부족한 점을 구체적으로 지적해 줘.",
        );
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
        assert_eq!(plan.max_tokens, u64::MAX);
        assert!(plan.require_completeness_check);
    }

    #[test]
    fn project_structure_question_uses_maximum_analysis_budget() {
        let plan = ResponsePlan::from_question(
            "현재 연결된 프로젝트의 실제 디렉터리 구조를 분석해줘. 파일 트리를 실제 코드에 근거해 설명해줘.",
        );
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
        assert_eq!(plan.max_tokens, u64::MAX);
    }

    #[test]
    fn http_api_inventory_uses_maximum_analysis_budget() {
        let plan = ResponsePlan::from_question(
            "현재 프로젝트에 구현된 HTTP API 전체 목록을 조사해줘. 라우트 정의를 직접 확인해줘.",
        );
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
        assert_eq!(plan.max_tokens, u64::MAX);
    }

    #[test]
    fn async_runtime_question_uses_maximum_analysis_budget() {
        let plan = ResponsePlan::from_question(
            "Tokio Runtime, Task 생성, Channel, 공유 상태 관리가 실제 코드에서 어떻게 구현되어 있는지 확인해줘.",
        );
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
        assert_eq!(plan.max_tokens, u64::MAX);
    }

    #[test]
    fn websocket_implementation_question_uses_maximum_analysis_budget() {
        let plan = ResponsePlan::from_question(
            "이 프로젝트에서 WebSocket을 이용한 실시간 통신 구조를 설명해줘. 실제 구현이 없다면 없다고 답변해.",
        );
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
        assert_eq!(plan.max_tokens, u64::MAX);
    }

    #[test]
    fn long_document_question() {
        let plan = ResponsePlan::from_question("전체 아키텍처 기술 문서를 작성해 줘.");
        assert_eq!(plan.mode, ResponseMode::LongDocument);
        assert_eq!(plan.max_tokens, u64::MAX);
    }
}
