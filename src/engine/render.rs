//! Bounded `next` portfolio rendering (<= 8,192 bytes), `show`, and `validate` output formatting.

use crate::canon::canonical_bytes;
use crate::capabilities::{build_id, CAPABILITIES};
use crate::engine::frontier::Portfolio;
use crate::git::store::RepoState;
use crate::schema::policy::policy_warnings;
use serde_json::{json, Value};

pub const NEXT_LIMIT: usize = 8_192;

/// Renders `zzzzops next` JSON output respecting the 8,192-byte cap unless `all` is true.
pub fn render_next(portfolio: &Portfolio, all: bool) -> Value {
    let mut out = json!({
        "ok": true,
        "actions": portfolio.actions,
        "needs_human": portfolio.needs_human,
        "waiting": portfolio.waiting,
        "running": portfolio.running,
        "wake_at": portfolio.wake_at,
        "blockers": portfolio.blockers,
        "orphan_leases": portfolio.orphan_leases,
        "truncated": false,
    });
    if all || canonical_bytes(&out).len() <= NEXT_LIMIT {
        return out;
    }

    // Progressively truncate waiting -> actions -> needs_human while keeping valid JSON structure.
    if let Some(obj) = out.as_object_mut() {
        obj.insert("waiting".into(), json!([]));
        obj.insert("truncated".into(), json!(true));
    }
    while canonical_bytes(&out).len() > NEXT_LIMIT {
        let len_actions = out["actions"].as_array().map_or(0, Vec::len);
        let len_human = out["needs_human"].as_array().map_or(0, Vec::len);
        if len_actions > 1 {
            out["actions"].as_array_mut().expect("arr").pop();
        } else if len_human > 1 {
            out["needs_human"].as_array_mut().expect("arr").pop();
        } else {
            break;
        }
    }
    out
}

/// Renders `zzzzops show G` JSON representation.
pub fn render_show_json(
    goal_id: u64,
    doc: &Value,
    tip: &str,
    portfolio: &Portfolio,
    node_filter: Option<&str>,
) -> Value {
    let ge = portfolio.goals.get(&goal_id);
    let mut nodes_json = serde_json::Map::new();
    if let Some(g) = ge {
        for (nid, ev) in &g.nodes {
            if node_filter.is_some_and(|f| f != nid) {
                continue;
            }
            nodes_json.insert(
                nid.clone(),
                json!({
                    "kind": ev.kind,
                    "stage": ev.stage,
                    "done": ev.done,
                    "ok": ev.ok,
                    "stale": ev.stale,
                    "blocked": ev.blocked,
                    "skipped": ev.skipped,
                    "input_fp": ev.input_fp,
                    "eligible": ev.eligible,
                    "start_reason": ev.start_reason,
                    "live_corrections": ev.live_corrections.len(),
                    "live_notes": ev.live_notes.len(),
                }),
            );
        }
    }
    json!({
        "ok": true,
        "goal": goal_id,
        "commit": tip,
        "document": doc,
        "nodes": nodes_json,
    })
}

/// Renders human-readable text output for `zzzzops show G` when `--json` is omitted.
pub fn render_show_text(goal_id: u64, doc: &Value, tip: &str, portfolio: &Portfolio) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Goal G{goal_id}: {} [{}]",
        doc["title"].as_str().unwrap_or(""),
        doc["state"].as_str().unwrap_or("open")
    ));
    lines.push(format!("Commit: {tip}"));
    if let Some(rel) = doc.get("release").filter(|v| !v.is_null()) {
        lines.push(format!("Release: {rel}"));
    }
    if let Some(ge) = portfolio.goals.get(&goal_id) {
        lines.push("Nodes:".into());
        for (nid, ev) in &ge.nodes {
            let status = if ev.skipped {
                "skipped"
            } else if ev.ok {
                "ok"
            } else if ev.blocked {
                "blocked"
            } else if ev.stale {
                "stale"
            } else if ev.eligible {
                ev.start_reason.unwrap_or("eligible")
            } else {
                "pending"
            };
            lines.push(format!("  - {nid} ({}): {status}", ev.kind));
        }
    }
    lines.join("\n")
}

/// Renders `zzzzops validate` JSON summary.
pub fn render_validate(
    state: &RepoState,
    warnings: Vec<String>,
    policy_impact: Option<Value>,
) -> Value {
    let mut pol_warns = policy_warnings(&state.policy);
    pol_warns.extend(warnings);
    json!({
        "ok": true,
        "engine": {
            "build": build_id(),
            "capabilities": CAPABILITIES,
        },
        "integration_branch": state.integration_branch,
        "goals_checked": state.goals.len(),
        "invalid_goals": state.invalid_goals,
        "policy_branches": state.policy_branches,
        "warnings": pol_warns,
        "policy_impact": policy_impact,
    })
}
