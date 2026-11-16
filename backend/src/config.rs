use serde::Deserialize;
use std::fs;
use std::path::Path;

#[derive(Debug, Deserialize)]
pub struct CraiConfig {
    pub system_prompt: String,
    pub coding_conventions: CodingConventions,
    pub response_preferences: ResponsePreferences,
    pub project_rules: ProjectRules,
}

#[derive(Debug, Deserialize)]
pub struct CodingConventions {
    pub cpp: CppConfig,
    pub rust: RustConfig,
    pub general: GeneralCodingConfig,
}

#[derive(Debug, Deserialize)]
pub struct CppConfig {
    pub standard: String,
    pub style: String,
    pub prefer_raii: bool,
    pub explain_memory_management: bool,
}

#[derive(Debug, Deserialize)]
pub struct RustConfig {
    pub edition: String,
    pub prefer_ownership: bool,
    pub explain_lifetimes: bool,
    pub avoid_unnecessary_clone: bool,
}

#[derive(Debug, Deserialize)]
pub struct GeneralCodingConfig {
    pub explain_design_decisions: bool,
    pub consider_performance: bool,
    pub consider_concurrency: bool,
}

#[derive(Debug, Deserialize)]
pub struct ResponsePreferences {
    pub response: ResponseConfig,
    pub evidence: EvidenceConfig,
}

#[derive(Debug, Deserialize)]
pub struct ResponseConfig {
    pub language: String,
    #[serde(rename = "technical_terms")]
    pub technical_terms: String,
    pub detail_level: String,
    pub structure: String,
    pub show_code_examples: bool,
    pub explain_internal_mechanisms: bool,
}

#[derive(Debug, Deserialize)]
pub struct EvidenceConfig {
    pub distinguish_facts_and_inferences: bool,
    pub avoid_unsupported_claims: bool,
}

#[derive(Debug, Deserialize)]
pub struct ProjectRules {
    pub general: GeneralProjectRules,
    pub development: DevelopmentRules,
}

#[derive(Debug, Deserialize)]
pub struct GeneralProjectRules {
    pub preserve_existing_architecture: bool,
    pub minimize_unnecessary_changes: bool,
    pub explain_modified_files: bool,
    pub require_build_verification: bool,
}

#[derive(Debug, Deserialize)]
pub struct DevelopmentRules {
    pub ai_may_suggest_code: bool,
    pub ai_may_modify_files: bool,
    pub ai_may_execute_build: bool,
    pub user_controls_build_and_testing: bool,
}

pub fn load_config(config_dir: &Path) -> Result<CraiConfig, String> {
    let system_prompt_path = config_dir.join("system_prompt.txt");
    let coding_path = config_dir.join("coding_conventions.toml");
    let response_path = config_dir.join("response_preferences.toml");
    let project_path = config_dir.join("project_rules.toml");

    let system_prompt = fs::read_to_string(&system_prompt_path)
        .map_err(|e| format!("Failed to read system_prompt.txt: {e}"))?;

    if system_prompt.trim().is_empty() {
        return Err("system_prompt.txt is empty".to_string());
    }

    let coding_text = fs::read_to_string(&coding_path)
        .map_err(|e| format!("Failed to read coding_conventions.toml: {e}"))?;

    let response_text = fs::read_to_string(&response_path)
        .map_err(|e| format!("Failed to read response_preferences.toml: {e}"))?;

    let project_text = fs::read_to_string(&project_path)
        .map_err(|e| format!("Failed to read project_rules.toml: {e}"))?;

    let coding_conventions = toml::from_str(&coding_text)
        .map_err(|e| format!("Invalid coding_conventions.toml: {e}"))?;

    let response_preferences = toml::from_str(&response_text)
        .map_err(|e| format!("Invalid response_preferences.toml: {e}"))?;

    let project_rules =
        toml::from_str(&project_text).map_err(|e| format!("Invalid project_rules.toml: {e}"))?;

    Ok(CraiConfig {
        system_prompt,
        coding_conventions,
        response_preferences,
        project_rules,
    })
}
