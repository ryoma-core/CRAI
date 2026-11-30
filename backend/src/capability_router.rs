use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Capability {
    Architecture,
    CodeChange,
    CriticalReview,
    Verification,
    AssetProduction,
    GeneralReasoning,
}

impl Capability {
    fn as_str(self) -> &'static str {
        match self {
            Self::Architecture => "architecture",
            Self::CodeChange => "code_change",
            Self::CriticalReview => "critical_review",
            Self::Verification => "verification",
            Self::AssetProduction => "asset_production",
            Self::GeneralReasoning => "general_reasoning",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoutePlan {
    pub role: String,
    pub primary_capability: Capability,
    pub required_capabilities: Vec<Capability>,
    pub runtime_key: Option<&'static str>,
    pub fallback_allowed: bool,
    pub isolation_required: bool,
    pub rationale: &'static str,
}

impl RoutePlan {
    pub fn as_json(&self, intent: &str) -> Value {
        json!({
            "role": self.role,
            "intent": intent,
            "primary_capability": self.primary_capability.as_str(),
            "required_capabilities": self.required_capabilities.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
            "runtime_key": self.runtime_key,
            "fallback_allowed": self.fallback_allowed,
            "isolation_required": self.isolation_required,
            "rationale": self.rationale,
            "selection_policy": "deterministic_role_capability_v1"
        })
    }
}

fn intent_capabilities(intent: &str) -> Vec<Capability> {
    let value = intent.to_ascii_lowercase();
    let mut required = Vec::new();
    if [
        "implement",
        "code",
        "patch",
        "refactor",
        "fix",
        "수정",
        "구현",
        "코드",
    ]
    .iter()
    .any(|needle| value.contains(needle))
    {
        required.push(Capability::CodeChange);
    }
    if ["test", "verify", "verification", "검증", "테스트", "빌드"]
        .iter()
        .any(|needle| value.contains(needle))
    {
        required.push(Capability::Verification);
    }
    if ["review", "audit", "security", "reviewer", "검토", "보안"]
        .iter()
        .any(|needle| value.contains(needle))
    {
        required.push(Capability::CriticalReview);
    }
    if ["architecture", "design", "dependency", "설계", "아키텍처"]
        .iter()
        .any(|needle| value.contains(needle))
    {
        required.push(Capability::Architecture);
    }
    required
}

pub fn plan(role: &str, intent: &str) -> Result<RoutePlan, String> {
    let (primary, runtime_key, isolation_required, rationale) = match role {
        "Architect" | "architect" => (Capability::Architecture, Some("architect"), false, "Architecture and dependency reasoning remains assigned to Architect."),
        "Developer" | "developer" => (Capability::CodeChange, Some("developer"), false, "Implementation remains assigned to Developer; reviewer/tester findings are not substituted."),
        "Reviewer" | "reviewer" => (Capability::CriticalReview, Some("reviewer"), true, "Critical review requires a role-isolated Reviewer runtime when configured."),
        "Tester" | "tester" => (Capability::Verification, Some("tester"), true, "Verification requires a role-isolated Tester runtime when configured."),
        "Asset Agent" | "asset_agent" => (Capability::AssetProduction, None, true, "Asset production is delegated to the paired workstation worker, not a model runtime."),
        "assistant" | "Assistant" => (Capability::GeneralReasoning, None, false, "General reasoning remains on the default assistant runtime."),
        _ => return Err(format!("Unsupported agent role: {role}")),
    };
    let mut required = vec![primary];
    for capability in intent_capabilities(intent) {
        if !required.contains(&capability) {
            required.push(capability);
        }
    }
    Ok(RoutePlan {
        role: role.to_string(),
        primary_capability: primary,
        required_capabilities: required,
        runtime_key,
        // A shared runtime may be used only when no role-specific endpoint is configured.
        // A configured but unhealthy specialist endpoint must fail closed at invocation time.
        fallback_allowed: !isolation_required,
        isolation_required,
        rationale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewer_and_tester_are_isolated_capability_routes() {
        let reviewer = plan("Reviewer", "security review").unwrap();
        let tester = plan("Tester", "run tests and verify").unwrap();
        assert_eq!(reviewer.primary_capability, Capability::CriticalReview);
        assert_eq!(tester.primary_capability, Capability::Verification);
        assert!(reviewer.isolation_required);
        assert!(tester.isolation_required);
        assert!(!reviewer.fallback_allowed);
        assert!(!tester.fallback_allowed);
    }

    #[test]
    fn developer_intent_adds_verification_capability_without_changing_role() {
        let route = plan("Developer", "implement code and add tests").unwrap();
        assert_eq!(route.primary_capability, Capability::CodeChange);
        assert!(route
            .required_capabilities
            .contains(&Capability::Verification));
        assert_eq!(route.role, "Developer");
    }

    #[test]
    fn asset_agent_never_routes_to_model_runtime() {
        let route = plan("Asset Agent", "create Blender asset").unwrap();
        assert_eq!(route.primary_capability, Capability::AssetProduction);
        assert_eq!(route.runtime_key, None);
        assert!(route.isolation_required);
    }

    #[test]
    fn unknown_roles_are_rejected() {
        assert!(plan("Unknown", "anything").is_err());
    }
}
