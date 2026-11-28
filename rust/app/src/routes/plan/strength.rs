//! The strength and mobility routine catalogue (`app/strength_routines.py`).
//!
//! The library is data: `strength_routines.json` was dumped from `ROUTINE_LIBRARY` (insertion
//! order kept). Only hydration and week progression are logic.

use std::sync::OnceLock;

use serde_json::{Map, Value, json};

static LIBRARY: OnceLock<Map<String, Value>> = OnceLock::new();

fn library() -> &'static Map<String, Value> {
    LIBRARY.get_or_init(|| match serde_json::from_str(include_str!("strength_routines.json")) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    })
}

/// `urllib.parse.quote_plus` (UTF-8, safe characters `_.-~`).
fn quote_plus(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// `exercise_demo_url` (strength_routines.py:118).
fn demo_url(name: &str) -> String {
    format!("https://www.youtube.com/results?search_query={}", quote_plus(&format!("{name} exercise proper form")))
}

/// Extra sets per exercise: +1 every 2 weeks from week 3, capped at +2 (strength_routines.py:141).
fn progression_sets(week_number: i64) -> i64 {
    if week_number < 3 { 0 } else { ((week_number - 1) / 2).min(2) }
}

/// A routine as `StrengthRoutine` serialises it, with `added` extra sets per exercise.
fn hydrate(raw: &Value, added: i64) -> Value {
    let exercises: Vec<Value> = raw["exercises"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|ex| {
                    let name = ex["name"].as_str().unwrap_or_default();
                    let sets = ex["sets"].as_i64().unwrap_or(0) + added;
                    let note = if added == 0 {
                        ex["note"].clone()
                    } else {
                        // strength_routines.py:152-160
                        let suffix = format!("Progression: +{added} set{} this week", if added != 1 { "s" } else { "" });
                        match ex["note"].as_str() {
                            Some(n) if !n.is_empty() => Value::String(format!("{n}; {suffix}")),
                            _ => Value::String(suffix),
                        }
                    };
                    json!({"name": name, "sets": sets, "reps": ex["reps"], "note": note, "demo_url": demo_url(name)})
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "id": raw["id"], "name": raw["name"], "focus": raw["focus"],
        "duration_min": raw["duration_min"], "exercises": exercises,
    })
}

/// `get_routine(id) is not None`.
pub fn has_routine(routine_id: &str) -> bool {
    library().contains_key(routine_id)
}

/// `catalog_summary()` (strength_routines.py:174): one `  - id: name — focus` line per routine, for the plan prompt.
pub fn catalog_summary() -> String {
    let text = |raw: &Value, key: &str| raw[key].as_str().unwrap_or_default().to_string();
    library()
        .values()
        .map(|raw| format!("  - {}: {} \u{2014} {}", text(raw, "id"), text(raw, "name"), text(raw, "focus")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every routine, in library order (`GET /strength-routines`).
pub fn catalogue() -> Vec<Value> {
    library().values().map(|raw| hydrate(raw, 0)).collect()
}

/// `get_routine_for_week`: hydrated and scaled for progressive load; `None` for an unknown id.
pub fn routine_for_week(routine_id: &str, week_number: i64) -> Option<Value> {
    library().get(routine_id).map(|raw| hydrate(raw, progression_sets(week_number)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_has_six_routines_in_order() {
        let all = catalogue();
        assert_eq!(all.len(), 6);
        assert_eq!(all[0]["id"], "running-base");
        assert_eq!(all[5]["id"], "full-body");
    }

    #[test]
    fn demo_urls_are_quote_plus() {
        assert_eq!(
            demo_url("World's greatest stretch"),
            "https://www.youtube.com/results?search_query=World%27s+greatest+stretch+exercise+proper+form"
        );
        assert!(demo_url("Toe spread & short-foot").contains("Toe+spread+%26+short-foot"));
        assert!(demo_url("Romanian deadlift (single-leg)").contains("%28single-leg%29"));
    }

    #[test]
    fn progression_follows_the_week() {
        assert_eq!([1, 2, 3, 4, 5, 6, 9].map(progression_sets), [0, 0, 1, 1, 2, 2, 2]);
        let w3 = routine_for_week("running-base", 3).unwrap_or_default();
        assert_eq!(w3["exercises"][0]["sets"], 4);
        assert_eq!(w3["exercises"][0]["note"], "Keep knee tracking over toes; Progression: +1 set this week");
        assert_eq!(w3["exercises"][3]["note"], "Progression: +1 set this week");
        let w5 = routine_for_week("running-base", 5).unwrap_or_default();
        assert!(w5["exercises"][0]["note"].as_str().unwrap_or("").ends_with("+2 sets this week"));
        assert!(routine_for_week("nope", 1).is_none());
    }
}
