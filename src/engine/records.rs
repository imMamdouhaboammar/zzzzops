//! Pure findings, response validation, filter verdicts, and human review transitions (SPEC §4.14–4.15).

use crate::error::{ErrorCode, Refused, Result};
use crate::fingerprint::out_fp;
use crate::schema::workflow::Graph;
use crate::schema::{is_material, is_owner_question};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Validates that `responses` exactly matches live correction IDs and enforces upheld/format invariants.
pub fn check_responses(responses: &Map<String, Value>, corrections: &[Value]) -> Result<()> {
    let expected: BTreeSet<String> = corrections
        .iter()
        .filter_map(|f| f.get("id").and_then(Value::as_str).map(String::from))
        .collect();
    let given: BTreeSet<String> = responses.keys().cloned().collect();

    if given != expected {
        let missing: Vec<String> = expected.difference(&given).cloned().collect();
        let extra: Vec<String> = given.difference(&expected).cloned().collect();
        let mut msg_parts = Vec::new();
        if !missing.is_empty() {
            msg_parts.push(format!("respond to: {}", missing.join(", ")));
        }
        if !extra.is_empty() {
            msg_parts.push(format!("no longer live: {}", extra.join(", ")));
        }
        let respond_to: Vec<Value> = corrections
            .iter()
            .filter(|f| {
                f.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| missing.contains(&id.to_string()))
            })
            .cloned()
            .collect();
        let why: Map<String, Value> = extra
            .iter()
            .map(|id| (id.clone(), Value::String("not_live".into())))
            .collect();
        return Err(Refused::new(ErrorCode::Validation, msg_parts.join("; "))
            .with_details(json!({
                "respond_to": respond_to,
                "no_longer_live": extra,
                "why": why,
            }))
            .with_hint("Answer every ID in respond_to with 'fixed: ...' or 'disputed: ...' and drop obsolete keys."));
    }

    for f in corrections {
        let fid = f["id"].as_str().unwrap_or("");
        let resp = responses.get(fid).and_then(Value::as_str).unwrap_or("");
        let valid_prefix = (resp.starts_with("fixed: ") && resp.len() > "fixed: ".len())
            || (resp.starts_with("disputed: ") && resp.len() > "disputed: ".len());
        if !valid_prefix {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("responses.{fid} must start with 'fixed: ' or 'disputed: '"),
            ));
        }
        if f.get("upheld").and_then(Value::as_bool) == Some(true) && resp.starts_with("disputed:") {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("{fid} was upheld by the human: fix it, do not dispute it"),
            ));
        }
    }
    Ok(())
}

/// Processes findings submitted by an agent (review or non-review) and returns `(findings, ok)`.
pub fn process_findings(
    graph: &Graph,
    doc: &Value,
    node: &str,
    prior_record: Option<&Value>,
    given: &[Value],
    attempt: u64,
    decision: Option<&str>,
) -> Result<(Vec<Value>, bool)> {
    let mut result = Vec::new();
    let latest: BTreeMap<String, Value> = prior_record
        .and_then(|r| r.get("findings"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|f| {
                    f.get("id")
                        .and_then(Value::as_str)
                        .map(|id| (id.to_string(), f.clone()))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut status_updates = BTreeMap::new();
    if graph.is_review(node) {
        update_prior_findings(doc, node, &latest, given, &mut status_updates, &mut result)?;
    } else {
        for f in given {
            if f.get("id").is_some() {
                return Err(Refused::new(
                    ErrorCode::Validation,
                    "only review nodes give prior findings a status",
                ));
            }
            if f.get("follows").is_some() {
                return Err(Refused::new(
                    ErrorCode::Validation,
                    "only review nodes give a finding `follows`",
                ));
            }
        }
    }

    append_new_findings(
        graph,
        doc,
        node,
        &latest,
        &status_updates,
        given,
        attempt,
        &mut result,
    )?;

    let ok = compute_review_ok(graph, node, &result, decision)?;
    Ok((result, ok))
}

fn update_prior_findings(
    doc: &Value,
    node: &str,
    latest: &BTreeMap<String, Value>,
    given: &[Value],
    status_updates: &mut BTreeMap<String, String>,
    result: &mut Vec<Value>,
) -> Result<()> {
    for f in given {
        if let Some(id) = f.get("id").and_then(Value::as_str) {
            let st = f.get("status").and_then(Value::as_str).ok_or_else(|| {
                Refused::new(
                    ErrorCode::Validation,
                    format!("finding {id}: status required"),
                )
            })?;
            if !matches!(st, "open" | "resolved") {
                return Err(Refused::new(
                    ErrorCode::Validation,
                    format!("finding {id}: status must be 'open' or 'resolved'"),
                ));
            }
            status_updates.insert(id.to_string(), st.to_string());
        }
    }

    for (fid, old_f) in latest {
        if old_f.get("target").and_then(Value::as_str) == Some(node) {
            continue;
        }
        let old_status = old_f
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("open");
        if old_status != "open" {
            if let Some(new_st) = status_updates.get(fid) {
                if new_st != "resolved" {
                    return Err(Refused::new(
                        ErrorCode::Validation,
                        format!("closed finding {fid} cannot be reopened; raise a new finding with `follows`"),
                    ));
                }
            }
            continue;
        }
        let new_st = status_updates.get(fid).ok_or_else(|| {
            Refused::new(
                ErrorCode::Validation,
                format!("give a status (open|resolved) for prior finding {fid}"),
            )
        })?;
        let mut updated = old_f.clone();
        if new_st == "resolved" {
            updated["status"] = Value::String("resolved".into());
        } else {
            let target = old_f["target"].as_str().unwrap_or("");
            let resp = response_of(doc, target, fid);
            let disputed = resp.as_deref().is_some_and(|r| r.starts_with("disputed:"));
            let prev_rounds = old_f.get("rounds").and_then(Value::as_u64).unwrap_or(1);
            updated["response"] = resp.map(Value::String).unwrap_or(Value::Null);
            updated["rounds"] = json!(prev_rounds + if disputed { 1 } else { 0 });
        }
        result.push(updated);
    }

    for id in status_updates.keys() {
        if !latest.contains_key(id) {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("unknown finding id {id}"),
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_new_findings(
    graph: &Graph,
    doc: &Value,
    node: &str,
    latest: &BTreeMap<String, Value>,
    status_updates: &BTreeMap<String, String>,
    given: &[Value],
    attempt: u64,
    result: &mut Vec<Value>,
) -> Result<()> {
    let anc = graph.ancestors(node);
    let skip = doc.get("skip").and_then(Value::as_object);
    let mut seq = 0_u64;

    for f in given {
        if f.get("id").is_some() {
            continue;
        }
        seq += 1;
        let followed = if let Some(fid) = f.get("follows").and_then(Value::as_str) {
            let prev = latest.get(fid).ok_or_else(|| {
                Refused::new(
                    ErrorCode::Validation,
                    format!("follows: {fid} not in previous review"),
                )
            })?;
            if prev.get("status").and_then(Value::as_str) == Some("open")
                && status_updates.get(fid).map(String::as_str) != Some("resolved")
            {
                return Err(Refused::new(
                    ErrorCode::Validation,
                    format!("follows: {fid} must be resolved when raising a narrowed follow-up"),
                ));
            }
            Some(prev)
        } else {
            None
        };

        let target = f
            .get("target")
            .and_then(Value::as_str)
            .or_else(|| followed.and_then(|p| p.get("target").and_then(Value::as_str)))
            .or_else(|| graph.subject(node))
            .unwrap_or("");

        if target.is_empty()
            || target == node
            || !anc.contains(target)
            || skip.is_some_and(|s| s.contains_key(target))
        {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("finding target {target:?} must be a non-skipped ancestor of {node}"),
            ));
        }

        let (tfp, tatt) = target_fence(graph, doc, target);
        let rounds = if let Some(prev) = followed.filter(|p| p["target"] == target) {
            let prev_id = prev["id"].as_str().unwrap_or("");
            let resp = response_of(doc, target, prev_id)
                .or_else(|| {
                    prev.get("response")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_default();
            let base_rounds = prev.get("rounds").and_then(Value::as_u64).unwrap_or(1);
            base_rounds + if resp.starts_with("disputed:") { 1 } else { 0 }
        } else {
            1
        };

        let mut nf = json!({
            "id": format!("{node}:{attempt}:{seq}"),
            "target": target,
            "target_fp": tfp,
            "target_attempt": tatt,
            "text": f.get("text").and_then(Value::as_str).unwrap_or(""),
            "status": "open",
            "response": Value::Null,
            "rounds": rounds,
            "upheld": false,
            "note": Value::Null,
        });
        if let Some(prev) = followed {
            nf["follows"] = prev["id"].clone();
        }
        if graph.filter_of(node).is_some() {
            let mat = f.get("material").and_then(Value::as_bool).unwrap_or(true);
            if !mat && is_owner_question(f) {
                return Err(Refused::new(
                    ErrorCode::Validation,
                    "an owner question is always material: set material: true",
                ));
            }
            nf["material"] = json!(mat);
            nf["impact"] = f.get("impact").cloned().unwrap_or_else(|| json!(""));
        }
        if graph.lens_defs(node).is_some() {
            if let Some(lens) = f.get("lens") {
                nf["lens"] = lens.clone();
            }
        }
        result.push(nf);
    }
    Ok(())
}

fn compute_review_ok(
    graph: &Graph,
    node: &str,
    result: &[Value],
    decision: Option<&str>,
) -> Result<bool> {
    if !graph.is_review(node) {
        return Ok(true);
    }
    let ok = decision == Some("approved");
    if graph.filter_of(node).is_some() {
        if ok
            && result
                .iter()
                .any(|f| f.get("status").and_then(Value::as_str) == Some("open") && is_material(f))
        {
            return Err(Refused::new(
                ErrorCode::Validation,
                "approved requires no open material finding",
            ));
        }
        if !ok
            && !result
                .iter()
                .any(|f| f.get("status").and_then(Value::as_str) == Some("open"))
        {
            return Err(Refused::new(
                ErrorCode::Validation,
                "changes_requested requires an open finding",
            ));
        }
        return Ok(true);
    }
    if ok
        && result
            .iter()
            .any(|f| f.get("status").and_then(Value::as_str) == Some("open"))
    {
        return Err(Refused::new(
            ErrorCode::Validation,
            "approved requires no open findings",
        ));
    }
    if !ok
        && !result
            .iter()
            .any(|f| f.get("status").and_then(Value::as_str) == Some("open"))
    {
        return Err(Refused::new(
            ErrorCode::Validation,
            "changes_requested requires an open finding",
        ));
    }
    Ok(ok)
}

/// Collects open non-material findings from nodes filtered by `filter_node`.
pub fn collect_filter_candidates(doc: &Value, graph: &Graph, filter_node: &str) -> Vec<Value> {
    let mut cands = Vec::new();
    let Some(records) = doc.get("records").and_then(Value::as_object) else {
        return cands;
    };
    for (nid, rec) in records {
        if graph.filter_of(nid) == Some(filter_node) {
            if let Some(arr) = rec.get("findings").and_then(Value::as_array) {
                for f in arr {
                    if f.get("status").and_then(Value::as_str) == Some("open")
                        && f.get("material").and_then(Value::as_bool) == Some(false)
                    {
                        cands.push(f.clone());
                    }
                }
            }
        }
    }
    cands
}

/// Validates filter node `verdicts` covering every non-material open candidate.
pub fn validate_filter_verdicts(verdicts: &Map<String, Value>, candidates: &[Value]) -> Result<()> {
    for cand in candidates {
        let fid = cand.get("id").and_then(Value::as_str).unwrap_or("");
        let entry = verdicts.get(fid).ok_or_else(|| {
            Refused::new(
                ErrorCode::Validation,
                format!("filter verdicts missing non-material candidate {fid}"),
            )
        })?;
        let v = entry.get("verdict").and_then(Value::as_str).unwrap_or("");
        if !matches!(v, "keep" | "note") {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("verdicts.{fid}.verdict must be 'keep' or 'note'"),
            ));
        }
        let reason = entry.get("reason").and_then(Value::as_str).unwrap_or("");
        if reason.trim().is_empty() {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("verdicts.{fid}.reason must be non-empty"),
            ));
        }
    }
    Ok(())
}

fn response_of(doc: &Value, target: &str, fid: &str) -> Option<String> {
    doc.get("records")?
        .get(target)?
        .get("output")?
        .get("responses")?
        .get(fid)?
        .as_str()
        .map(String::from)
}

fn target_fence(graph: &Graph, doc: &Value, target: &str) -> (Value, Value) {
    if let Some(rec) = doc.get("records").and_then(|r| r.get(target)) {
        if rec.get("status").and_then(Value::as_str) == Some("done") {
            let fp = out_fp(graph, target, rec);
            let att = rec.get("attempt").cloned().unwrap_or(Value::Null);
            return (Value::String(fp), att);
        }
    }
    (Value::Null, Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upheld_finding_cannot_be_disputed() {
        let mut resp = Map::new();
        resp.insert("review_design:1:1".into(), json!("disputed: no need"));
        let corr = vec![json!({
            "id": "review_design:1:1",
            "target": "design",
            "text": "missing constraint",
            "upheld": true,
        })];
        let err = check_responses(&resp, &corr).unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert!(err.message.contains("upheld"));
    }
}
