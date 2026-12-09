//! Goal document, record, finding, and CLI input file validation (SPEC §3.3–3.13).

use crate::canon::{find_floats, goal_bytes};
use crate::release_id::ReleaseId;
use crate::schema::workflow::Graph;
use crate::schema::{
    finding_id_re, holder_re, request_key_re, sha_re, DOC_LIMIT, GOAL_SCHEMAS, SPEC_LIMIT,
    START_REASONS, TEXT_LIMIT,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Validates a `goal.json` document including 256 KiB size ceiling and dependency cycles.
pub fn validate_goal(
    doc: &Value,
    all_docs: Option<&BTreeMap<u64, Value>>,
    graph: Option<&Graph>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if !find_floats(doc).is_empty() {
        errors.push("goal document contains unsupported float or out-of-range integer".into());
    }
    if goal_bytes(doc).len() > DOC_LIMIT {
        errors.push(format!("goal document exceeds {DOC_LIMIT} bytes"));
    }
    let Some(obj) = doc.as_object() else {
        return vec!["goal must be a JSON object".into()];
    };
    let schema = obj.get("schema").and_then(Value::as_u64).unwrap_or(0);
    if !GOAL_SCHEMAS.contains(&schema) {
        errors.push(format!("unsupported goal schema: {schema}"));
    }
    if obj.get("id").and_then(Value::as_u64).unwrap_or(0) < 1 {
        errors.push("goal.id must be a positive integer".into());
    }
    match obj.get("title").and_then(Value::as_str) {
        Some(t) if !t.trim().is_empty() && !t.contains('\n') && t.len() <= TEXT_LIMIT => {}
        _ => errors.push("goal.title must be a single non-empty line".into()),
    }
    match obj.get("spec").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() && s.len() <= SPEC_LIMIT => {}
        _ => errors.push("goal.spec must be a non-empty string within spec limit".into()),
    }
    let state = obj.get("state").and_then(Value::as_str).unwrap_or("");
    if !matches!(state, "open" | "held" | "closed") {
        errors.push(format!("invalid goal.state {state:?}"));
    }
    if let Some(rel) = obj.get("release") {
        if !rel.is_null() {
            if let Err(err) = ReleaseId::parse(rel) {
                errors.push(format!("goal.release: {err}"));
            }
        }
    }
    validate_goal_skips_and_deps(obj, all_docs, graph, &mut errors);
    validate_goal_records(obj, &mut errors);
    errors
}

fn validate_goal_skips_and_deps(
    obj: &serde_json::Map<String, Value>,
    all_docs: Option<&BTreeMap<u64, Value>>,
    graph: Option<&Graph>,
    errors: &mut Vec<String>,
) {
    if let (Some(g), Some(skips)) = (graph, obj.get("skip").and_then(Value::as_object)) {
        for key in skips.keys() {
            if let Some((node, lens)) = key.split_once(':') {
                let valid = g
                    .lens_defs(node)
                    .and_then(|m| m.get(lens))
                    .and_then(|l| l.get("skippable"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if !valid {
                    errors.push(format!("skip.{key} is not skippable"));
                }
            } else if let Some(ndef) = g.nodes.get(key) {
                let skippable = ndef
                    .get("skippable")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if !skippable {
                    errors.push(format!("skip.{key} is not skippable"));
                }
            }
        }
    }
    if let (Some(docs), Some(gid)) = (all_docs, obj.get("id").and_then(Value::as_u64)) {
        if find_cycle(docs, gid).is_some() {
            errors.push(format!("goal {gid} has a dependency cycle"));
        }
    }
}

fn validate_goal_records(obj: &serde_json::Map<String, Value>, errors: &mut Vec<String>) {
    let Some(records) = obj.get("records").and_then(Value::as_object) else {
        return;
    };
    for (nid, rec) in records {
        let Some(robj) = rec.as_object() else {
            errors.push(format!("records.{nid} must be an object"));
            continue;
        };
        let status = robj.get("status").and_then(Value::as_str).unwrap_or("");
        if !matches!(status, "done" | "blocked") {
            errors.push(format!("records.{nid}.status invalid: {status:?}"));
        }
        if let Some(holder) = robj.get("holder").and_then(Value::as_str) {
            if !holder_re().is_match(holder) {
                errors.push(format!("records.{nid}.holder invalid: {holder:?}"));
            }
        }
        if let Some(reason) = robj.get("reason").and_then(Value::as_str) {
            if !START_REASONS.contains(&reason) {
                errors.push(format!("records.{nid}.reason invalid: {reason:?}"));
            }
        }
        if let Some(findings) = robj.get("findings").and_then(Value::as_array) {
            for f in findings {
                let fid = f.get("id").and_then(Value::as_str).unwrap_or("");
                if !finding_id_re().is_match(fid) {
                    errors.push(format!("records.{nid}: invalid finding id {fid:?}"));
                }
            }
        }
    }
}

/// Detects dependency cycles reachable from `start` across `docs`.
pub fn find_cycle(docs: &BTreeMap<u64, Value>, start: u64) -> Option<Vec<u64>> {
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut path = Vec::new();
    dfs_cycle(docs, start, &mut visiting, &mut visited, &mut path)
}

fn dfs_cycle(
    docs: &BTreeMap<u64, Value>,
    cur: u64,
    visiting: &mut BTreeSet<u64>,
    visited: &mut BTreeSet<u64>,
    path: &mut Vec<u64>,
) -> Option<Vec<u64>> {
    if visiting.contains(&cur) {
        let pos = path.iter().position(|x| *x == cur).unwrap_or(0);
        let mut cyc = path[pos..].to_vec();
        cyc.push(cur);
        return Some(cyc);
    }
    if visited.contains(&cur) {
        return None;
    }
    visiting.insert(cur);
    path.push(cur);
    if let Some(deps) = docs
        .get(&cur)
        .and_then(|d| d.get("depends_on"))
        .and_then(Value::as_array)
    {
        for dep in deps.iter().filter_map(Value::as_u64) {
            if let Some(cyc) = dfs_cycle(docs, dep, visiting, visited, path) {
                return Some(cyc);
            }
        }
    }
    path.pop();
    visiting.remove(&cur);
    visited.insert(cur);
    None
}

/// Validates input JSON for `zzzzops new --file`.
pub fn validate_new_file(val: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    if !find_floats(val).is_empty() {
        errors.push("new goal file contains unsupported floats".into());
    }
    let Some(obj) = val.as_object() else {
        return vec!["new goal file must be a JSON object".into()];
    };
    match obj.get("title").and_then(Value::as_str) {
        Some(t) if !t.trim().is_empty() && !t.contains('\n') && t.len() <= TEXT_LIMIT => {}
        _ => errors.push("title must be a non-empty single line".into()),
    }
    match obj.get("spec").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() && s.len() <= SPEC_LIMIT => {}
        _ => errors.push("spec must be a non-empty string".into()),
    }
    if let Some(rk) = obj.get("request_key").and_then(Value::as_str) {
        if !request_key_re().is_match(rk) {
            errors.push("request_key must match [A-Za-z0-9][A-Za-z0-9._-]{0,127}".into());
        }
    }
    if let Some(rel) = obj.get("release") {
        if let Err(e) = ReleaseId::parse(rel) {
            errors.push(format!("release: {e}"));
        }
    }
    if let Some(graph) = obj.get("graph") {
        match graph.as_str() {
            Some(g)
                if !g.trim().is_empty()
                    && !g.contains('\n')
                    && !g.contains('\r')
                    && g.len() <= TEXT_LIMIT => {}
            _ => errors.push("graph must be a non-empty single line".into()),
        }
    }
    errors
}

/// Validates agent submission JSON (`submit --output`).
pub fn validate_submit_output(graph: &Graph, node: &str, out: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    if !find_floats(out).is_empty() {
        errors.push("output contains unsupported floats".into());
    }
    let Some(obj) = out.as_object() else {
        return vec!["submit output must be a JSON object".into()];
    };
    let expected = graph.node_output_types(node);
    for (name, typ) in &expected {
        if typ == "checkpoint" || typ == "artifact" {
            if let Some(cp) = obj.get(name) {
                if typ == "checkpoint" {
                    let sha = cp.get("commit").and_then(Value::as_str).unwrap_or("");
                    if !sha_re().is_match(sha) {
                        errors.push(format!("output.{name}.commit must be a 40-hex sha"));
                    }
                }
            }
            continue;
        }
        if name == "findings" && graph.is_review(node) {
            continue;
        }
        if !obj.contains_key(name) {
            errors.push(format!("missing required output field {name:?}"));
        }
    }
    if graph.is_review(node) {
        let dec = obj.get("decision").and_then(Value::as_str).unwrap_or("");
        if !matches!(dec, "approved" | "changes_requested") {
            errors.push("review decision must be 'approved' or 'changes_requested'".into());
        }
    }
    errors
}

/// Validates `submit --blocked` payload.
pub fn validate_blocked_file(val: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = val.as_object() else {
        return vec!["blocked file must be a JSON object".into()];
    };
    let wf = obj.get("waiting_for").and_then(Value::as_str).unwrap_or("");
    if !matches!(wf, "human" | "agent") {
        errors.push("waiting_for must be 'human' or 'agent'".into());
    }
    let has_q = obj
        .get("question")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_i = obj
        .get("instructions")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_q && !has_i {
        errors.push("blocked file requires non-empty 'question' or 'instructions'".into());
    }
    errors
}

/// Validates `answer --file` payload.
pub fn validate_answer_file(is_review_human: bool, val: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = val.as_object() else {
        return vec!["answer file must be a JSON object".into()];
    };
    let quote = obj.get("quote").and_then(Value::as_str).unwrap_or("");
    let decided_by = obj.get("decided_by").and_then(Value::as_str).unwrap_or("");
    if quote.trim().is_empty() {
        errors.push("answer requires non-empty 'quote'".into());
    }
    if decided_by.trim().is_empty() {
        errors.push("answer requires non-empty 'decided_by'".into());
    }
    if is_review_human {
        let dec = obj.get("decision").and_then(Value::as_str).unwrap_or("");
        if !matches!(dec, "approved" | "changes_requested") {
            errors.push(
                "human review answer decision must be 'approved' or 'changes_requested'".into(),
            );
        }
    }
    errors
}
