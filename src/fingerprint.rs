//! Deterministic `v1` fingerprints over values, checkpoints, artifacts, and human questions (SPEC §4.8).

use crate::canon::hash_value;
use crate::schema::workflow::{Graph, Selector};
use crate::schema::{get_dotted, is_material};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const FP_VERSION: &str = "v1";

/// Computes a typed value fingerprint (`v1:change:...`, `v1:blob:...`, or `v1:sha256:...`).
pub fn fp(value: &Value, typ: &str) -> String {
    if !value.is_null() && typ == "checkpoint" {
        if let Some(change) = value.get("change").and_then(Value::as_str) {
            return format!("{FP_VERSION}:change:{change}");
        }
    }
    if !value.is_null() && typ == "artifact" {
        if let Some(blob) = value.get("blob").and_then(Value::as_str) {
            return format!("{FP_VERSION}:blob:{blob}");
        }
    }
    format!("{FP_VERSION}:sha256:{}", hash_value(value))
}

/// Computes the fingerprint for a named selector input on `node`.
pub fn fp_selected(graph: &Graph, node: &str, input_name: &str, value: &Value) -> String {
    let Some(sel) = graph.selectors.get(node).and_then(|m| m.get(input_name)) else {
        return fp(value, "string");
    };
    let typ = graph.selector_type(sel);
    match sel {
        Selector::Deps { .. } => {
            let mut sub = Map::new();
            if let Some(obj) = value.as_object() {
                for (k, v) in obj {
                    sub.insert(k.clone(), Value::String(fp(v, &typ)));
                }
            }
            format!("{FP_VERSION}:sha256:{}", hash_value(&Value::Object(sub)))
        }
        _ => fp(value, &typ),
    }
}

/// Combines per-input fingerprints into a single `input_fp`.
pub fn compute_input_fp(fp_parts: &BTreeMap<String, Value>) -> String {
    let map: Map<String, Value> = fp_parts
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    format!("{FP_VERSION}:sha256:{}", hash_value(&Value::Object(map)))
}

/// Computes output fingerprint for a finished node record (`out_fp`).
pub fn out_fp(graph: &Graph, node: &str, record: &Value) -> String {
    let mut parts = Map::new();
    let empty_obj = Map::new();
    let outputs = record
        .get("output")
        .and_then(Value::as_object)
        .unwrap_or(&empty_obj);
    for (name, typ) in graph.node_output_types(node) {
        let val = outputs.get(&name).unwrap_or(&Value::Null);
        parts.insert(name, Value::String(fp(val, &typ)));
    }
    if graph.is_review(node) {
        let mut open_ids: Vec<String> = record
            .get("findings")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|f| {
                        f.get("status").and_then(Value::as_str) == Some("open")
                            && (graph.filter_of(node).is_none() || is_material(f))
                    })
                    .filter_map(|f| f.get("id").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        open_ids.sort();
        parts.insert(
            "_open_findings".into(),
            Value::String(fp(&json!(open_ids), "list")),
        );
    }
    format!("{FP_VERSION}:sha256:{}", hash_value(&Value::Object(parts)))
}

/// Computes question fence fingerprint (`--fp`) for `answer`.
pub fn question_fp(
    goal_id: u64,
    node: &str,
    prompt_hash: &str,
    inputs: &Value,
    extras: &Value,
) -> String {
    let payload = json!({
        "goal": goal_id,
        "node": node,
        "prompt": prompt_hash,
        "inputs": inputs,
        "extras": extras,
    });
    format!("{FP_VERSION}:sha256:{}", hash_value(&payload))
}

/// Resolves a dotted goal selector against a goal document.
pub fn resolve_goal_field(doc: &Value, field: &str) -> Value {
    get_dotted(doc, field).cloned().unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_and_artifact_use_identity_prefixes() {
        let cp = json!({"commit": "a".repeat(40), "change": "deadbeef"});
        assert_eq!(fp(&cp, "checkpoint"), "v1:change:deadbeef");
        let art = json!({"path": "x.md", "blob": "cafebabe"});
        assert_eq!(fp(&art, "artifact"), "v1:blob:cafebabe");
        assert!(fp(&json!("hello"), "text").starts_with("v1:sha256:"));
    }
}
