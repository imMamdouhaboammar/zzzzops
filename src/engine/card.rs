//! Bounded task card construction and deterministic shrinking (<= 4,096 bytes, SPEC §3.14, §4.20).

use crate::canon::canonical_bytes;
use crate::engine::frontier::NodeEval;
use crate::engine::records::collect_filter_candidates;
use crate::git::store::RepoState;
use crate::memory::{store::search_memories, MemoryConfig};
use crate::schema::workflow::Graph;
use serde_json::{json, Map, Value};

pub const CARD_LIMIT: usize = 4_096;
const INLINE_LIMIT: usize = 600;

/// Constructs a bounded task card JSON payload for `zzzzops start` on an agent node.
#[allow(clippy::too_many_arguments)]
pub fn build_task_card(
    goal_id: u64,
    doc: &Value,
    graph: &Graph,
    state: &RepoState,
    ev: &NodeEval,
    attempt: u64,
    holder: &str,
    reason: &str,
    worktree_path: Option<&str>,
) -> Value {
    let ndef = &graph.nodes[&ev.node];
    let prompt_file = ndef.get("prompt").and_then(Value::as_str).unwrap_or("");
    let prompt_text = state.prompts.get(prompt_file).cloned().unwrap_or_default();

    let mut instructions = Map::new();
    if let Some(inst_keys) = ndef.get("instructions").and_then(Value::as_array) {
        for key in inst_keys.iter().filter_map(Value::as_str) {
            if let Some(txt) = state.policy["instructions"].get(key) {
                instructions.insert(key.to_string(), txt.clone());
            }
        }
    }

    let lenses = collect_lenses(graph, doc, state, &ev.node);
    let memories = collect_memories(doc, state, &ev.node);
    let candidates = collect_filter_candidates(doc, graph, &ev.node);
    let prior_findings: Vec<Value> = doc
        .get("records")
        .and_then(|r| r.get(&ev.node))
        .and_then(|rec| rec.get("findings"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|f| f.get("status").and_then(Value::as_str) == Some("open"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let schema = output_schema(graph, &ev.node, ev.live_corrections.len());
    let commands = json!({
        "renew": format!("zzzzops renew {goal_id} {} --attempt {attempt}", ev.node),
        "abandon": format!("zzzzops abandon {goal_id} {} --attempt {attempt}", ev.node),
        "submit": format!("zzzzops submit {goal_id} {} --attempt {attempt} --as {holder} --output <out.json>", ev.node),
    });

    let mut card = json!({
        "ok": true,
        "goal": goal_id,
        "title": doc["title"],
        "node": ev.node,
        "attempt": attempt,
        "holder": holder,
        "reason": reason,
        "worktree": worktree_path,
        "prompt": prompt_text,
        "instructions": instructions,
        "inputs": ev.inputs,
        "lenses": lenses,
        "candidates": candidates,
        "prior_findings": prior_findings,
        "corrections": ev.live_corrections,
        "notes": ev.live_notes,
        "memories": memories,
        "output_schema": schema,
        "commands": commands,
    });
    shrink_card(&mut card, CARD_LIMIT);
    card
}

fn collect_memories(doc: &Value, state: &RepoState, node: &str) -> Vec<Value> {
    let mcfg = MemoryConfig::from_policy(&state.policy);
    if !mcfg.enabled || mcfg.inject_top_k == 0 {
        return Vec::new();
    }
    let title = doc["title"].as_str().unwrap_or("");
    let spec = doc["spec"].as_str().unwrap_or("");
    let query = format!("{title} {spec} {node}");
    let Ok(hits) = search_memories(&state.repo_root, &query, &[], mcfg.inject_top_k) else {
        return Vec::new();
    };
    hits.into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "kind": m.kind,
                "title": m.title,
                "body": m.body,
            })
        })
        .collect()
}

fn collect_lenses(graph: &Graph, doc: &Value, state: &RepoState, node: &str) -> Value {
    let Some(ldefs) = graph.lens_defs(node) else {
        return Value::Null;
    };
    let skips = doc.get("skip").and_then(Value::as_object);
    let mut active = Map::new();
    for (lname, ldef) in ldefs {
        let key = format!("{node}:{lname}");
        if skips.is_some_and(|s| s.contains_key(&key)) {
            continue;
        }
        let pfile = ldef.get("prompt").and_then(Value::as_str).unwrap_or("");
        active.insert(
            lname.clone(),
            Value::String(state.prompts.get(pfile).cloned().unwrap_or_default()),
        );
    }
    Value::Object(active)
}

fn output_schema(graph: &Graph, node: &str, correction_count: usize) -> Value {
    let mut fields = Map::new();
    for (k, t) in graph.node_output_types(node) {
        fields.insert(k, Value::String(t));
    }
    if correction_count > 0 {
        fields.insert(
            "responses".into(),
            Value::String("object (fixed:/disputed: per correction id)".into()),
        );
    }
    Value::Object(fields)
}

/// Deterministically trims oversized card sections until serialized bytes <= `limit` without mutating checkpoints.
pub fn shrink_card(card: &mut Value, limit: usize) {
    if canonical_bytes(card).len() <= limit {
        return;
    }
    // 1. Trim lengthy instruction strings first.
    if let Some(inst) = card.get_mut("instructions").and_then(Value::as_object_mut) {
        for v in inst.values_mut() {
            clip_string(v, 180);
        }
    }
    if canonical_bytes(card).len() <= limit {
        return;
    }
    // 2. Trim prompt body while keeping actionable prefix.
    if let Some(p) = card.get_mut("prompt") {
        clip_string(p, INLINE_LIMIT);
    }
    if canonical_bytes(card).len() <= limit {
        return;
    }
    // 3. Trim non-checkpoint inputs (never alter checkpoint/artifact dicts).
    if let Some(inputs) = card.get_mut("inputs").and_then(Value::as_object_mut) {
        for v in inputs.values_mut() {
            if !is_checkpoint_or_artifact(v) {
                clip_string(v, 240);
            }
        }
    }
    if canonical_bytes(card).len() <= limit {
        return;
    }
    // 4. Compact lenses if still over budget.
    if let Some(lenses) = card.get_mut("lenses").and_then(Value::as_object_mut) {
        for v in lenses.values_mut() {
            clip_string(v, 140);
        }
    }
    if canonical_bytes(card).len() <= limit {
        return;
    }
    // 5. Drop non-blocking notes and memories before ever dropping instructions/commands.
    if let Some(obj) = card.as_object_mut() {
        obj.insert("notes".into(), json!([]));
    }
    if canonical_bytes(card).len() <= limit {
        return;
    }
    if let Some(obj) = card.as_object_mut() {
        obj.insert("memories".into(), json!([]));
    }
    if canonical_bytes(card).len() <= limit {
        return;
    }
    if let Some(p) = card.get_mut("prompt") {
        clip_string(p, 200);
    }
}

fn is_checkpoint_or_artifact(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|m| m.contains_key("commit") || m.contains_key("blob"))
}

fn clip_string(v: &mut Value, max_bytes: usize) {
    let Some(s) = v.as_str() else {
        return;
    };
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes.saturating_sub(3);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    *v = Value::String(format!("{}...", &s[..end]));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_card_respects_budget_and_preserves_checkpoints() {
        let mut card = json!({
            "ok": true,
            "goal": 1,
            "prompt": "x".repeat(5000),
            "instructions": {"review": "y".repeat(1200)},
            "inputs": {
                "code": {"commit": "a".repeat(40), "tree": "b".repeat(40), "change": "c".repeat(40)},
                "spec": "z".repeat(2000),
            },
            "notes": [{"id": "n1", "text": "note"}],
            "memories": [{"id": "m1", "kind": "lesson", "title": "Lesson", "body": "m".repeat(1500)}],
            "commands": {"submit": "zzzzops submit 1 design"},
        });
        shrink_card(&mut card, CARD_LIMIT);
        assert!(canonical_bytes(&card).len() <= CARD_LIMIT);
        assert_eq!(card["inputs"]["code"]["commit"], "a".repeat(40));
    }
}
