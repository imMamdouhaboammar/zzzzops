//! Policy schema validation, capability floor checks, and intent warnings (SPEC §3.2, §4.5).

use crate::canon::find_floats;
use crate::capabilities::{legacy_caps, supported_set};
use crate::release_id::ReleaseId;
use crate::schema::{is_valid_ref_segment, POLICY_SCHEMA};
use serde_json::Value;
use std::collections::BTreeSet;

const INTENT_KEYS: &[&str] = &["purpose", "serves", "not", "principles"];
const PLACEHOLDER: &str = "TODO:";

/// Extracts the required capability names from `settings.engine.requires` and legacy `min`.
pub fn required_caps(settings: &Value) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    let engine = match settings.get("engine").and_then(Value::as_object) {
        Some(e) => e,
        None => return Ok(out),
    };
    if let Some(reqs) = engine.get("requires") {
        let arr = reqs
            .as_array()
            .ok_or_else(|| "settings.engine.requires must be a list of strings".to_string())?;
        for item in arr {
            let s = item
                .as_str()
                .ok_or_else(|| "settings.engine.requires entries must be strings".to_string())?;
            out.insert(s.to_string());
        }
    }
    if let Some(min) = engine.get("min").and_then(Value::as_str) {
        if let Some(caps) = legacy_caps(min) {
            for c in caps {
                out.insert((*c).to_string());
            }
        } else {
            return Err(format!(
                "settings.engine.min {min:?} is not a supported legacy version"
            ));
        }
    }
    Ok(out)
}

/// Checks whether the running binary satisfies all capabilities required by policy.
pub fn missing_capabilities(settings: &Value) -> Result<Vec<String>, String> {
    let reqs = required_caps(settings)?;
    let supported = supported_set();
    Ok(reqs
        .into_iter()
        .filter(|cap| !supported.contains(cap.as_str()))
        .collect())
}

/// Non-fatal policy warnings (deprecated `engine.min`, `TODO:` intent placeholders).
pub fn policy_warnings(policy: &Value) -> Vec<String> {
    let mut warnings = Vec::new();
    let Some(settings) = policy.get("settings") else {
        return warnings;
    };
    if settings.get("engine").and_then(|e| e.get("min")).is_some() {
        warnings.push(
            "engine_min_deprecated: replace settings.engine.min with settings.engine.requires"
                .into(),
        );
    }
    if let Some(intent) = settings.get("intent").and_then(Value::as_object) {
        for key in INTENT_KEYS {
            if let Some(val) = intent.get(*key) {
                if has_placeholder(val) {
                    warnings.push(format!(
                        "intent_placeholder: settings.intent.{key} still contains {PLACEHOLDER}"
                    ));
                }
            }
        }
    }
    warnings
}

fn has_placeholder(val: &Value) -> bool {
    match val {
        Value::String(s) => s.contains(PLACEHOLDER),
        Value::Array(arr) => arr.iter().any(has_placeholder),
        _ => false,
    }
}

/// Validates `.zzzops/POLICY.json` structure and constraints.
pub fn validate_policy(policy: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    if !find_floats(policy).is_empty() {
        errors.push("policy must not contain floats or out-of-range integers".into());
    }
    let Some(root) = policy.as_object() else {
        return vec!["policy must be a JSON object".into()];
    };
    if root.get("schema_version").and_then(Value::as_u64) != Some(POLICY_SCHEMA) {
        errors.push(format!("schema_version must be {POLICY_SCHEMA}"));
    }
    let Some(settings) = root.get("settings").and_then(Value::as_object) else {
        errors.push("settings must be an object".into());
        return errors;
    };
    validate_settings(settings, &mut errors);
    if !root.get("instructions").is_some_and(Value::is_object) {
        errors.push("instructions must be an object".into());
    }
    errors
}

fn validate_settings(settings: &serde_json::Map<String, Value>, errors: &mut Vec<String>) {
    if let Err(err) = required_caps(&Value::Object(settings.clone())) {
        errors.push(err);
    }
    check_nonempty_str(settings, "integration_branch", errors);
    check_positive_int(settings, &["leases", "ttl_minutes"], errors);
    check_positive_int(settings, &["parallelism", "max_workers"], errors);
    check_positive_int(settings, &["goals", "first_id"], errors);

    if let Some(rel) = settings.get("releases").and_then(|r| r.get("current")) {
        if let Err(err) = ReleaseId::parse(rel) {
            errors.push(format!("settings.releases.current: {err}"));
        }
    } else {
        errors.push("settings.releases.current is required".into());
    }
    if let Some(merge_method) = settings
        .get("merge")
        .and_then(|m| m.get("method"))
        .and_then(Value::as_str)
    {
        if !matches!(merge_method, "merge" | "squash" | "rebase") {
            errors.push(format!("settings.merge.method invalid: {merge_method:?}"));
        }
    } else {
        errors.push("settings.merge.method is required".into());
    }
    if let Some(branching) = settings.get("branching") {
        validate_branching(branching, errors);
    }
}

fn check_nonempty_str(map: &serde_json::Map<String, Value>, key: &str, errors: &mut Vec<String>) {
    match map.get(key).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => {}
        _ => errors.push(format!("settings.{key} must be a non-empty string")),
    }
}

fn check_positive_int(
    map: &serde_json::Map<String, Value>,
    path: &[&str],
    errors: &mut Vec<String>,
) {
    let mut cur = map.get(path[0]);
    for seg in &path[1..] {
        cur = cur.and_then(|v| v.get(*seg));
    }
    match cur.and_then(Value::as_u64) {
        Some(v) if v >= 1 => {}
        _ => errors.push(format!(
            "settings.{} must be a positive integer",
            path.join(".")
        )),
    }
}

fn validate_branching(branching: &Value, errors: &mut Vec<String>) {
    let Some(obj) = branching.as_object() else {
        errors.push("settings.branching must be an object".into());
        return;
    };
    for key in ["production_branch", "release_prefix", "hotfix_prefix"] {
        match obj.get(key).and_then(Value::as_str) {
            Some(s) if is_valid_ref_segment(s.trim_end_matches('/')) => {}
            _ => errors.push(format!(
                "settings.branching.{key} must be a valid git ref prefix/branch"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::templates::DEFAULT_TEMPLATES;

    #[test]
    fn default_policy_validates_with_intent_warnings_only() {
        let raw = DEFAULT_TEMPLATES
            .iter()
            .find(|t| t.rel_path == "POLICY.json")
            .unwrap()
            .content;
        let val: Value = serde_json::from_str(raw).unwrap();
        assert!(
            validate_policy(&val).is_empty(),
            "errors: {:?}",
            validate_policy(&val)
        );
        assert!(!policy_warnings(&val).is_empty());
        assert!(missing_capabilities(&val["settings"]).unwrap().is_empty());
    }
}
