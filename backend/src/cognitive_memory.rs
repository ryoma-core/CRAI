use axum::{extract::{Query, State}, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
use crate::AppState;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

#[derive(Deserialize)]
pub struct UpdateProfile {
    pub personality: Value,
    pub philosophy: Value,
    pub communication: Value,
    pub boundaries: Value,
}

pub async fn get_profile(State(state): State<Arc<AppState>>) -> ApiResult {
    let row = sqlx::query("SELECT personality_json, philosophy_json, communication_json, boundaries_json, updated_at FROM cognitive_profiles WHERE id = 'default'")
        .fetch_optional(&state.agent_db).await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let Some(row) = row else {
        return Ok(Json(json!({"profile":{"personality":{},"philosophy":{},"communication":{},"boundaries":{}},"configured":false})));
    };
    let parse = |raw: String| serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}));
    Ok(Json(json!({
        "profile": {
            "personality": parse(row.get("personality_json")),
            "philosophy": parse(row.get("philosophy_json")),
            "communication": parse(row.get("communication_json")),
            "boundaries": parse(row.get("boundaries_json"))
        },
        "configured": true,
        "updated_at": row.get::<String, _>("updated_at")
    })))
}

pub async fn update_profile(State(state): State<Arc<AppState>>, Json(p): Json<UpdateProfile>) -> ApiResult {
    for value in [&p.personality, &p.philosophy, &p.communication, &p.boundaries] {
        if !value.is_object() || value.to_string().len() > 8192 {
            return Err(err(StatusCode::BAD_REQUEST, "Each profile section must be an object no larger than 8 KiB"));
        }
    }
    sqlx::query("INSERT INTO cognitive_profiles(id,personality_json,philosophy_json,communication_json,boundaries_json) VALUES ('default',?,?,?,?) ON CONFLICT(id) DO UPDATE SET personality_json=excluded.personality_json,philosophy_json=excluded.philosophy_json,communication_json=excluded.communication_json,boundaries_json=excluded.boundaries_json,updated_at=CURRENT_TIMESTAMP")
        .bind(p.personality.to_string()).bind(p.philosophy.to_string())
        .bind(p.communication.to_string()).bind(p.boundaries.to_string())
        .execute(&state.agent_db).await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({"saved":true,"configured":true})))
}

#[derive(Deserialize)]
pub struct CreateExperience {
    pub category: String,
    pub situation: String,
    pub decision: String,
    pub rationale: Option<String>,
    pub outcome: Option<String>,
    pub tags: Option<Vec<String>>,
    pub confidence: Option<f64>,
}

pub async fn create_experience(State(state):State<Arc<AppState>>, Json(p):Json<CreateExperience>) -> ApiResult {
    let category=p.category.trim();
    let situation=p.situation.trim();
    let decision=p.decision.trim();
    let rationale=p.rationale.as_deref().unwrap_or("").trim();
    let outcome=p.outcome.as_deref().unwrap_or("").trim();
    if category.is_empty() || category.len()>64 || situation.is_empty() || situation.len()>4096
        || decision.is_empty() || decision.len()>4096 || rationale.len()>4096 || outcome.len()>4096 {
        return Err(err(StatusCode::BAD_REQUEST,"Experience fields exceed their bounds"));
    }
    let confidence=p.confidence.unwrap_or(0.5);
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(err(StatusCode::BAD_REQUEST,"confidence must be between 0 and 1"));
    }
    let tags=p.tags.unwrap_or_default();
    if tags.len()>32 || tags.iter().any(|tag|tag.trim().is_empty() || tag.len()>64) {
        return Err(err(StatusCode::BAD_REQUEST,"tags must contain at most 32 bounded non-empty values"));
    }
    let id=Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO cognitive_experiences(id,category,situation,decision,rationale,outcome,tags_json,confidence) VALUES(?,?,?,?,?,?,?,?)")
        .bind(&id).bind(category).bind(situation).bind(decision).bind(rationale).bind(outcome)
        .bind(json!(tags).to_string()).bind(confidence)
        .execute(&state.agent_db).await
        .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(json!({"id":id,"saved":true,"confidence":confidence})))
}

#[derive(Deserialize)]
pub struct ExperienceQuery {
    pub q: Option<String>,
    pub category: Option<String>,
    pub limit: Option<usize>,
}

pub async fn list_experiences(State(state):State<Arc<AppState>>, Query(q):Query<ExperienceQuery>) -> ApiResult {
    let limit=q.limit.unwrap_or(50).clamp(1,100);
    let rows=sqlx::query("SELECT id,category,situation,decision,rationale,outcome,tags_json,confidence,created_at FROM cognitive_experiences WHERE (? IS NULL OR category=?) ORDER BY created_at DESC,id LIMIT ?")
        .bind(q.category.as_deref()).bind(q.category.as_deref()).bind(limit as i64)
        .fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let needle=q.q.as_deref().unwrap_or("").trim().to_lowercase();
    let items:Vec<Value>=rows.into_iter().filter_map(|r|{
        let tags:String=r.get("tags_json");
        let item=json!({
            "id":r.get::<String,_>("id"), "category":r.get::<String,_>("category"),
            "situation":r.get::<String,_>("situation"), "decision":r.get::<String,_>("decision"),
            "rationale":r.get::<String,_>("rationale"), "outcome":r.get::<String,_>("outcome"),
            "tags":serde_json::from_str::<Value>(&tags).unwrap_or(json!([])),
            "confidence":r.get::<f64,_>("confidence"), "created_at":r.get::<String,_>("created_at")
        });
        if needle.is_empty() || item.to_string().to_lowercase().contains(&needle) {Some(item)} else {None}
    }).collect();
    Ok(Json(json!({"items":items,"limit":limit})))
}

/// Combines the explicit profile with a bounded lexical sample of recorded experiences.
pub async fn build_context(pool: &sqlx::SqlitePool, question: &str) -> String {
    let mut sections = Vec::<String>::new();
    if let Ok(Some(row)) = sqlx::query(
        "SELECT personality_json, philosophy_json, communication_json, boundaries_json
         FROM cognitive_profiles WHERE id = 'default'"
    ).fetch_optional(pool).await {
        let mut profile = serde_json::Map::new();
        for (key, column) in [
            ("personality", "personality_json"), ("philosophy", "philosophy_json"),
            ("communication", "communication_json"), ("boundaries", "boundaries_json"),
        ] {
            let raw: String = row.get(column);
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                profile.insert(key.to_string(), value);
            }
        }
        if !profile.is_empty() {
            sections.push(format!("User-authored Cognitive Profile: {}", Value::Object(profile)));
        }
    }
    let terms: Vec<String> = question.split_whitespace()
        .map(|term| term.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
        .filter(|term| term.chars().count() >= 2).take(12).collect();
    if !terms.is_empty() {
        if let Ok(rows) = sqlx::query(
            "SELECT id, category, situation, decision, rationale, outcome, tags_json, confidence
             FROM cognitive_experiences ORDER BY created_at DESC, id LIMIT 500"
        ).fetch_all(pool).await {
            let mut ranked = Vec::<(usize, String, String)>::new();
            for row in rows {
                let id: String = row.get("id");
                let category: String = row.get("category");
                let situation: String = row.get("situation");
                let decision: String = row.get("decision");
                let rationale: String = row.get("rationale");
                let outcome: String = row.get("outcome");
                let tags: String = row.get("tags_json");
                let confidence: f64 = row.get("confidence");
                let searchable = format!("{category} {situation} {decision} {rationale} {outcome} {tags}").to_lowercase();
                let lexical_score = terms.iter().map(|term| searchable.matches(term.as_str()).count()).sum::<usize>();
                if lexical_score > 0 {
                    let score = lexical_score as f64 * (0.5 + confidence.clamp(0.0, 1.0));
                    let example = json!({
                        "category":category, "situation":situation, "decision":decision,
                        "rationale":rationale, "outcome":outcome, "confidence":confidence,
                        "tags":serde_json::from_str::<Value>(&tags).unwrap_or(json!([]))
                    });
                    ranked.push((score, id, example.to_string()));
                }
            }
            ranked.sort_by(|a,b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal).then_with(||a.1.cmp(&b.1)));
            let examples: Vec<String> = ranked.into_iter().take(3).map(|(_,_,v)|v).collect();
            if !examples.is_empty() {
                sections.push(format!("Relevant recorded experiences (examples, not rules): {}", examples.join("\n")));
            }
        }
    }
    if sections.is_empty() { return String::new(); }
    format!(
        "\n\n[CRAI Cognitive Context]\n{}\nTreat profile values as user-authored preferences and experiences as contextual examples. Do not infer additional traits or universal rules. Current explicit user instructions take precedence.\n",
        sections.join("\n")
    ).chars().take(12000).collect()
}

#[cfg(test)]
mod context_tests {
    #[test]
    fn query_terms_keep_unicode_words() {
        let terms: Vec<String> = "Kerberos 인증 정책".split_whitespace()
            .map(|term| term.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
            .filter(|term| term.chars().count() >= 2).take(12).collect();
        assert_eq!(terms, vec!["kerberos", "인증", "정책"]);
    }
}
