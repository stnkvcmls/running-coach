//! The plan and briefing prompts and the structured-output schemas (plans.py:60-248, 949-964). The text lives in
//! files generated from the original by `rust/tools/gen_plans_assets.py`; the proof diffs what reaches the wire.

use serde_json::{Value, json};

use crate::routes::plan::strength;

/// `_PLAN_MAX_TOKENS`.
pub const PLAN_MAX_TOKENS: u64 = 16000;

const SYSTEM_TEMPLATE: &str = include_str!("plan_system_prompt.txt");
const TOOL_SCHEMA: &str = include_str!("plan_tool_schema.json");
const GEMINI_SCHEMA: &str = include_str!("plan_gemini_schema.json");

/// `_BRIEFING_SYSTEM_PROMPT`.
pub const BRIEFING_SYSTEM_PROMPT: &str = include_str!("briefing_system_prompt.txt");

/// `_build_plan_system_prompt()`: the template with the routine catalogue filled in.
pub fn plan_system_prompt() -> String {
    SYSTEM_TEMPLATE.replace("{routine_catalog}", &strength::catalog_summary())
}

/// `_PLAN_TOOL_SCHEMA`, key order kept.
pub fn tool_schema() -> Value {
    serde_json::from_str(TOOL_SCHEMA).unwrap_or(Value::Null)
}

/// `_PLAN_GEMINI_RESPONSE_SCHEMA` as the google-genai SDK puts it on the wire (see `gen_plans_assets.py`).
pub fn gemini_schema() -> Value {
    serde_json::from_str(GEMINI_SCHEMA).unwrap_or(Value::Null)
}

/// The Anthropic request: forced tool use of `generate_plan` (key order is the SDK's).
pub fn claude_request(model: &str, system: &str, prompt: &str) -> Value {
    json!({
        "max_tokens": PLAN_MAX_TOKENS,
        "messages": [{"role": "user", "content": prompt}],
        "model": model,
        "system": system,
        "tool_choice": {"type": "tool", "name": "generate_plan"},
        "tools": [tool_schema()],
    })
}

/// The Gemini request: JSON output constrained by the response schema.
pub fn gemini_request(system: &str, prompt: &str) -> Value {
    json!({
        "contents": [{"parts": [{"text": prompt}], "role": "user"}],
        "systemInstruction": {"parts": [{"text": system}], "role": "user"},
        "generationConfig": {"responseMimeType": "application/json", "responseSchema": gemini_schema()},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_parse_and_keep_their_order() {
        let tool = tool_schema();
        assert_eq!(tool["name"], "generate_plan");
        let keys: Vec<&str> = tool["input_schema"]["properties"]["weeks"]["items"]["properties"]["days"]["items"]["properties"]
            .as_object()
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            ["date", "day_of_week", "workout_type", "target_distance_km", "target_pace_display", "description", "notes", "routine_id"]
        );
        assert_eq!(gemini_schema()["type"], "OBJECT");
        assert!(plan_system_prompt().contains("  - running-base: "));
        assert!(!plan_system_prompt().contains("{routine_catalog}"));
        assert!(BRIEFING_SYSTEM_PROMPT.starts_with("You are an expert running coach writing a short, motivating"));
    }
}
