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
        ];

        let technical_keywords = [
            "rust",
            "c++",
            "linux",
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
            (ResponseMode::LongDocument, 20_480)
        } else if deep_keywords.iter().any(|k| q.contains(k)) || numbered_sections >= 4 {
            (ResponseMode::DeepAnalysis, 8_192)
        } else if technical_keywords.iter().any(|k| q.contains(k)) {
            (ResponseMode::Technical, 4_096)
        } else {
            (ResponseMode::Simple, 1_024)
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
        assert_eq!(plan.max_tokens, 1024);
    }

    #[test]
    fn technical_question() {
        let plan = ResponsePlan::from_question("Rust Ownership을 설명해 줘.");
        assert_eq!(plan.mode, ResponseMode::Technical);
        assert_eq!(plan.max_tokens, 4096);
    }

    #[test]
    fn deep_analysis_question() {
        let plan = ResponsePlan::from_question("Borrow Checker를 심층 분석해 줘.");
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
        assert_eq!(plan.max_tokens, 8192);
    }

    #[test]
    fn numbered_request() {
        let plan = ResponsePlan::from_question(
            "다음을 분석해 줘.\n1. Ownership\n2. Borrowing\n3. Lifetime\n4. NLL",
        );
        assert_eq!(plan.mode, ResponseMode::DeepAnalysis);
    }

    #[test]
    fn long_document_question() {
        let plan = ResponsePlan::from_question("전체 아키텍처 기술 문서를 작성해 줘.");
        assert_eq!(plan.mode, ResponseMode::LongDocument);
        assert_eq!(plan.max_tokens, 20480);
    }
}
