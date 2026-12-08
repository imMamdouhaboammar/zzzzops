//! Two-pass deterministic frontier evaluator and portfolio scheduler (SPEC §4.9–4.11).

use crate::fingerprint::{compute_input_fp, fp_selected, question_fp, resolve_goal_field};
use crate::git::leases::Lease;
use crate::git::store::RepoState;
use crate::release_id::ReleaseId;
use crate::schema::workflow::{Graph, Selector};
use crate::schema::{is_material, is_owner_question};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct NodeEval {
    pub node: String,
    pub kind: String,
    pub stage: String,
    pub skipped: bool,
    pub done: bool,
    pub ok: bool,
    pub stale: bool,
    pub blocked: bool,
    pub inputs: Map<String, Value>,
    pub fp_parts: BTreeMap<String, Value>,
    pub input_fp: String,
    pub start_reason: Option<&'static str>,
    pub eligible: bool,
    pub unmet_deps: Vec<String>,
    pub live_corrections: Vec<Value>,
    pub live_notes: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct GoalEval {
    pub goal_id: u64,
    pub title: String,
    pub state: String,
    pub release: ReleaseId,
    pub priority: i64,
    pub nodes: BTreeMap<String, NodeEval>,
    pub actions: Vec<Value>,
    pub needs_human: Vec<Value>,
    pub waiting: Vec<Value>,
    pub running: Vec<Value>,
    pub round_counts: BTreeMap<String, usize>,
    pub terminal_done: bool,
}

#[derive(Debug, Clone)]
pub struct Portfolio {
    pub goals: BTreeMap<u64, GoalEval>,
    pub actions: Vec<Value>,
    pub needs_human: Vec<Value>,
    pub waiting: Vec<Value>,
    pub running: Vec<Value>,
    pub wake_at: Option<i64>,
    pub blockers: Vec<Value>,
    pub orphan_leases: Vec<Value>,
}

/// Evaluates all goals and leases into an ordered `Portfolio`.
pub fn evaluate_portfolio(
    state: &RepoState,
    graphs: &BTreeMap<String, Graph>,
    now: i64,
    filter_goals: Option<&BTreeSet<u64>>,
) -> Portfolio {
    let mut blockers = Vec::new();
    if !state.policy_branches.is_empty() && state.preview_ref.is_none() {
        blockers.push(json!({
            "code": "policy_branch",
            "branches": state.policy_branches,
            "message": "open policy branch pauses new work until merged or deleted",
        }));
    }
    let default_rel = ReleaseId::parse(&state.policy["settings"]["releases"]["current"])
        .unwrap_or_else(|_| ReleaseId::parse(&json!(1)).expect("1 valid"));

    let mut evals = BTreeMap::new();
    let order = goal_eval_order(&state.goals);
    for gid in order {
        let doc = &state.goals[&gid];
        let gname = doc["graph"].as_str().unwrap_or("default");
        let Some(graph) = graphs.get(gname) else {
            continue;
        };
        let eval = evaluate_goal(gid, doc, graph, state, &evals, &default_rel, now);
        evals.insert(gid, eval);
    }

    let orphan_leases = find_orphan_leases(state, graphs);
    let mut actions = Vec::new();
    let mut needs_human = Vec::new();
    let mut waiting = Vec::new();
    let mut running = Vec::new();
    let mut wake_at: Option<i64> = None;

    for (gid, ge) in &evals {
        if let Some(allowed) = filter_goals {
            if !allowed.contains(gid) {
                continue;
            }
        }
        actions.extend(ge.actions.clone());
        needs_human.extend(ge.needs_human.clone());
        waiting.extend(ge.waiting.clone());
        running.extend(ge.running.clone());
    }
    for lease in state.leases.values() {
        if !lease.is_expired(now) {
            let exp = lease.last_active + lease.timeout;
            wake_at = Some(wake_at.map_or(exp, |w| w.min(exp)));
        }
    }

    sort_items(&mut actions);
    sort_items(&mut needs_human);

    Portfolio {
        goals: evals,
        actions,
        needs_human,
        waiting,
        running,
        wake_at,
        blockers,
        orphan_leases,
    }
}

fn evaluate_goal(
    gid: u64,
    doc: &Value,
    graph: &Graph,
    state: &RepoState,
    prior_evals: &BTreeMap<u64, GoalEval>,
    default_rel: &ReleaseId,
    now: i64,
) -> GoalEval {
    let title = doc["title"].as_str().unwrap_or("").to_string();
    let goal_state = doc["state"].as_str().unwrap_or("open").to_string();
    let release = doc
        .get("release")
        .filter(|v| !v.is_null())
        .and_then(|v| ReleaseId::parse(v).ok())
        .unwrap_or_else(|| default_rel.clone());
    let priority = doc.get("priority").and_then(Value::as_i64).unwrap_or(0);
    let skips = doc.get("skip").and_then(Value::as_object);
    let records = doc.get("records").and_then(Value::as_object);
    let deps: Vec<u64> = doc
        .get("depends_on")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();

    // Pass 1: resolve inputs, fingerprints, and base done/stale state in topological order.
    let mut node_evals: BTreeMap<String, NodeEval> = BTreeMap::new();
    for nid in &graph.order {
        let ndef = &graph.nodes[nid];
        let kind = ndef["kind"].as_str().unwrap_or("agent").to_string();
        let stage = ndef["stage"].as_str().unwrap_or("delivery").to_string();
        let mut skipped = skips.is_some_and(|s| s.contains_key(nid));
        let rec = records.and_then(|r| r.get(nid));
        let (inputs, fp_parts, unmet_deps) =
            resolve_node_inputs(nid, graph, doc, &deps, state, prior_evals, &node_evals);
        if !skipped && ndef.get("when").and_then(Value::as_str) == Some("route") {
            let route_active = inputs.get("route").and_then(Value::as_bool) == Some(true);
            if !route_active && !unmet_deps.iter().any(|u| u == "route") {
                skipped = true;
            }
        }
        let input_fp = compute_input_fp(&fp_parts);

        let rec_status = rec.and_then(|r| r.get("status")).and_then(Value::as_str);
        let done = rec_status == Some("done");
        let blocked = rec_status == Some("blocked");
        let rec_ok = rec
            .and_then(|r| r.get("ok"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let rec_fp = rec.and_then(|r| r.get("input_fp")).and_then(Value::as_str);
        let stale = done && rec_fp != Some(input_fp.as_str());
        let ok = skipped || (done && rec_ok && !stale && unmet_deps.is_empty());

        node_evals.insert(
            nid.clone(),
            NodeEval {
                node: nid.clone(),
                kind,
                stage,
                skipped,
                done,
                ok,
                stale,
                blocked,
                inputs,
                fp_parts,
                input_fp,
                start_reason: None,
                eligible: false,
                unmet_deps,
                live_corrections: Vec::new(),
                live_notes: Vec::new(),
            },
        );
    }

    // Pass 2: collect live findings/notes per target node and compute start reasons & eligibility.
    let (corrections_map, notes_map, escalated_human) =
        collect_live_findings(gid, doc, graph, &node_evals);
    for (nid, corr) in corrections_map {
        if let Some(ev) = node_evals.get_mut(&nid) {
            if !corr.is_empty() {
                ev.ok = false;
            }
            ev.live_corrections = corr;
        }
    }
    for (nid, notes) in notes_map {
        if let Some(ev) = node_evals.get_mut(&nid) {
            ev.live_notes = notes;
        }
    }

    let mut actions = Vec::new();
    let mut needs_human = escalated_human;
    let mut waiting = Vec::new();
    let mut running = Vec::new();
    let round_counts = compute_round_counts(doc, graph);

    for nid in &graph.order {
        let ev = node_evals.get(nid).expect("node exists").clone();
        if goal_state != "open" || ev.skipped {
            continue;
        }
        let lease = state.leases.get(&(gid, nid.clone()));
        classify_node(
            gid,
            &title,
            &release,
            priority,
            doc,
            graph,
            state,
            &ev,
            &node_evals,
            lease,
            now,
            &mut actions,
            &mut needs_human,
            &mut waiting,
            &mut running,
        );
        let sr = compute_start_reason(doc, &ev, &node_evals, graph);
        if let Some(mut_ev) = node_evals.get_mut(nid) {
            mut_ev.start_reason = sr;
            mut_ev.eligible = sr.is_some() && lease.is_none_or(|l| l.is_expired(now));
        }
    }

    let terminal_done = graph
        .terminal
        .iter()
        .all(|t| node_evals.get(t).is_some_and(|e| e.ok));

    GoalEval {
        goal_id: gid,
        title,
        state: goal_state,
        release,
        priority,
        nodes: node_evals,
        actions,
        needs_human,
        waiting,
        running,
        round_counts,
        terminal_done,
    }
}

fn resolve_node_inputs(
    nid: &str,
    graph: &Graph,
    doc: &Value,
    deps: &[u64],
    state: &RepoState,
    prior_evals: &BTreeMap<u64, GoalEval>,
    node_evals: &BTreeMap<String, NodeEval>,
) -> (Map<String, Value>, BTreeMap<String, Value>, Vec<String>) {
    let mut inputs = Map::new();
    let mut fp_parts = BTreeMap::new();
    let mut unmet = Vec::new();

    let Some(sels) = graph.selectors.get(nid) else {
        return (inputs, fp_parts, unmet);
    };
    let inputs_def = graph.nodes[nid].get("inputs").and_then(Value::as_object);
    for (iname, sel) in sels {
        let idef = inputs_def.and_then(|m| m.get(iname));
        let optional = idef
            .and_then(|d| d.get("optional"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let is_context = idef
            .and_then(|d| d.get("context"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let (val, ready) = resolve_selector(sel, doc, deps, state, prior_evals, node_evals);
        if !ready && !optional {
            unmet.push(iname.clone());
        }
        inputs.insert(iname.clone(), val.clone());
        if !is_context {
            let f = fp_selected(graph, nid, iname, &val);
            fp_parts.insert(iname.clone(), Value::String(f));
        }
    }
    (inputs, fp_parts, unmet)
}

fn resolve_selector(
    sel: &Selector,
    doc: &Value,
    deps: &[u64],
    state: &RepoState,
    prior_evals: &BTreeMap<u64, GoalEval>,
    node_evals: &BTreeMap<String, NodeEval>,
) -> (Value, bool) {
    match sel {
        Selector::Goal { field } => (resolve_goal_field(doc, field), true),
        Selector::Node { node, out, sub } => {
            let up_ok = node_evals.get(node).is_some_and(|e| e.ok);
            let mut val = doc
                .get("records")
                .and_then(|r| r.get(node))
                .and_then(|r| r.get("output"))
                .and_then(|o| o.get(out))
                .cloned()
                .unwrap_or(Value::Null);
            if let Some(subpath) = sub {
                val = crate::schema::get_dotted(&val, subpath)
                    .cloned()
                    .unwrap_or(Value::Null);
            }
            (val, up_ok)
        }
        Selector::Deps { node, out, sub } => {
            let mut dep_map = Map::new();
            let mut all_ready = true;
            for dep_id in deps {
                let dep_ok = prior_evals
                    .get(dep_id)
                    .and_then(|ge| ge.nodes.get(node))
                    .is_some_and(|e| e.ok);
                if !dep_ok {
                    all_ready = false;
                }
                let mut val = state
                    .goals
                    .get(dep_id)
                    .and_then(|d| d.get("records"))
                    .and_then(|r| r.get(node))
                    .and_then(|r| r.get("output"))
                    .and_then(|o| o.get(out))
                    .cloned()
                    .unwrap_or(Value::Null);
                if let Some(subpath) = sub {
                    val = crate::schema::get_dotted(&val, subpath)
                        .cloned()
                        .unwrap_or(Value::Null);
                }
                dep_map.insert(dep_id.to_string(), val);
            }
            (Value::Object(dep_map), all_ready)
        }
    }
}

type FindingsMaps = (
    BTreeMap<String, Vec<Value>>,
    BTreeMap<String, Vec<Value>>,
    Vec<Value>,
);

fn collect_live_findings(
    gid: u64,
    doc: &Value,
    graph: &Graph,
    node_evals: &BTreeMap<String, NodeEval>,
) -> FindingsMaps {
    let mut corrections: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut notes: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut escalated = Vec::new();
    let Some(records) = doc.get("records").and_then(Value::as_object) else {
        return (corrections, notes, escalated);
    };

    for (carrier, rec) in records {
        if let Some(flt) = graph.filter_of(carrier) {
            let filter_ready = node_evals.get(flt).is_some_and(|fe| fe.done && !fe.stale);
            if !filter_ready {
                continue;
            }
        }
        let Some(findings) = rec.get("findings").and_then(Value::as_array) else {
            continue;
        };
        let filter_verdicts = graph.filter_of(carrier).and_then(|flt| {
            records
                .get(flt)
                .and_then(|fr| fr.get("output"))
                .and_then(|o| o.get("verdicts"))
                .and_then(Value::as_object)
        });
        for f in findings {
            if f.get("status").and_then(Value::as_str) != Some("open") {
                continue;
            }
            let target = f.get("target").and_then(Value::as_str).unwrap_or("");
            if target.is_empty() || node_evals.get(target).is_some_and(|e| e.skipped) {
                continue;
            }
            let fid = f.get("id").and_then(Value::as_str).unwrap_or("");
            let verdict = filter_verdicts
                .and_then(|v| v.get(fid))
                .and_then(|entry| entry.get("verdict"))
                .and_then(Value::as_str);

            let blocking = is_material(f) || verdict == Some("keep");
            if !blocking {
                notes.entry(target.to_string()).or_default().push(f.clone());
                continue;
            }
            let rounds = f.get("rounds").and_then(Value::as_u64).unwrap_or(1);
            let upheld = f.get("upheld").and_then(Value::as_bool).unwrap_or(false);
            if rounds >= 2 && !upheld {
                escalated.push(json!({
                    "kind": "disputed_finding",
                    "goal": gid,
                    "node": carrier,
                    "target": target,
                    "finding_id": fid,
                    "question": f.get("text").cloned().unwrap_or(Value::Null),
                }));
            } else {
                corrections
                    .entry(target.to_string())
                    .or_default()
                    .push(f.clone());
            }
        }
    }
    (corrections, notes, escalated)
}

fn compute_start_reason(
    doc: &Value,
    ev: &NodeEval,
    node_evals: &BTreeMap<String, NodeEval>,
    graph: &Graph,
) -> Option<&'static str> {
    if !ev.unmet_deps.is_empty() {
        return None;
    }
    if let Some(preds) = graph.predecessors.get(&ev.node) {
        if preds
            .iter()
            .any(|p| !node_evals.get(p).is_some_and(|pe| pe.ok))
        {
            return None;
        }
    }
    let rec = doc.get("records").and_then(|r| r.get(&ev.node));
    if !ev.live_corrections.is_empty() {
        return Some("reopened");
    }
    if ev.blocked {
        let wf = rec
            .and_then(|r| r.get("blocked"))
            .and_then(|b| b.get("waiting_for"))
            .and_then(Value::as_str);
        return if wf == Some("agent") {
            Some("retry")
        } else {
            None
        };
    }
    if !ev.done {
        return Some("new");
    }
    if ev.stale {
        return Some("stale");
    }
    if !ev.ok {
        return Some("not_ok");
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn classify_node(
    gid: u64,
    title: &str,
    release: &ReleaseId,
    priority: i64,
    doc: &Value,
    graph: &Graph,
    state: &RepoState,
    ev: &NodeEval,
    node_evals: &BTreeMap<String, NodeEval>,
    lease: Option<&Lease>,
    now: i64,
    actions: &mut Vec<Value>,
    needs_human: &mut Vec<Value>,
    waiting: &mut Vec<Value>,
    running: &mut Vec<Value>,
) {
    if let Some(l) = lease {
        if !l.is_expired(now) {
            running.push(json!({
                "goal": gid,
                "node": ev.node,
                "attempt": l.attempt,
                "holder": l.holder,
                "expires_at": l.last_active + l.timeout,
            }));
            return;
        }
    }
    let rec = doc.get("records").and_then(|r| r.get(&ev.node));
    if ev.blocked {
        if let Some(b) = rec.and_then(|r| r.get("blocked")) {
            if b.get("waiting_for").and_then(Value::as_str) == Some("human") {
                let qtext = b.get("question").and_then(Value::as_str).unwrap_or("");
                let prompt_name = graph.nodes[&ev.node]["prompt"].as_str().unwrap_or("");
                let phash = state
                    .prompt_hashes
                    .get(prompt_name)
                    .map(String::as_str)
                    .unwrap_or("");
                let fp = question_fp(gid, &ev.node, phash, &Value::Object(ev.inputs.clone()), b);
                needs_human.push(json!({
                    "kind": if is_owner_question(&json!({"text": qtext})) { "owner_question" } else { "blocked" },
                    "goal": gid,
                    "title": title,
                    "node": ev.node,
                    "stage": ev.stage,
                    "release": release.to_json_value(),
                    "priority": priority,
                    "question": qtext,
                    "fp": fp,
                    "answer_template": {"quote": "<owner answer>", "decided_by": "<name>"},
                    "command": format!("zzzzops answer {gid} {} --fp {fp} --file answer.json", ev.node),
                }));
                return;
            }
        }
    }

    let Some(reason) = compute_start_reason(doc, ev, node_evals, graph) else {
        if !ev.done && !ev.unmet_deps.is_empty() {
            waiting.push(json!({"goal": gid, "node": ev.node, "unmet": ev.unmet_deps}));
        }
        return;
    };

    if ev.kind == "human" {
        let prompt_name = graph.nodes[&ev.node]["prompt"].as_str().unwrap_or("");
        let phash = state
            .prompt_hashes
            .get(prompt_name)
            .map(String::as_str)
            .unwrap_or("");
        let fp = question_fp(
            gid,
            &ev.node,
            phash,
            &Value::Object(ev.inputs.clone()),
            &json!(ev.live_notes),
        );
        let is_rev = graph.is_review(&ev.node);
        let tpl = if is_rev {
            json!({"decision": "approved", "quote": "<human approval>", "decided_by": "<name>"})
        } else {
            json!({"quote": "<human approval>", "decided_by": "<name>"})
        };
        needs_human.push(json!({
            "kind": "human_node",
            "goal": gid,
            "title": title,
            "node": ev.node,
            "stage": ev.stage,
            "release": release.to_json_value(),
            "priority": priority,
            "fp": fp,
            "answer_template": tpl,
            "command": format!("zzzzops answer {gid} {} --fp {fp} --file answer.json", ev.node),
        }));
    } else {
        let reclaim = if lease.is_some_and(|l| l.is_expired(now)) {
            " --reclaim"
        } else {
            ""
        };
        actions.push(json!({
            "goal": gid,
            "title": title,
            "node": ev.node,
            "kind": ev.kind,
            "stage": ev.stage,
            "release": release.to_json_value(),
            "priority": priority,
            "reason": reason,
            "capability": graph.nodes[&ev.node].get("capability").cloned().unwrap_or(Value::Null),
            "start": format!("zzzzops start {gid} {} --as <holder>{reclaim}", ev.node),
        }));
    }
}

fn compute_round_counts(doc: &Value, graph: &Graph) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let Some(records) = doc.get("records").and_then(Value::as_object) else {
        return counts;
    };
    for (nid, rec) in records {
        let stage = graph
            .nodes
            .get(nid)
            .and_then(|n| n.get("stage"))
            .and_then(Value::as_str)
            .unwrap_or("delivery");
        let cr = rec
            .get("correction_runs")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        *counts.entry(stage.to_string()).or_default() += cr;
    }
    counts
}

fn find_orphan_leases(state: &RepoState, graphs: &BTreeMap<String, Graph>) -> Vec<Value> {
    let mut orphans = Vec::new();
    for ((gid, node), lease) in &state.leases {
        let exists = state.goals.get(gid).is_some_and(|doc| {
            let gname = doc["graph"].as_str().unwrap_or("default");
            graphs
                .get(gname)
                .is_some_and(|g| g.nodes.contains_key(node))
        });
        if !exists {
            orphans.push(json!({"goal": gid, "node": node, "tip": lease.tip}));
        }
    }
    orphans
}

fn goal_eval_order(docs: &BTreeMap<u64, Value>) -> Vec<u64> {
    let mut order = Vec::new();
    let mut visited = BTreeSet::new();
    for gid in docs.keys() {
        visit_goal(*gid, docs, &mut visited, &mut order);
    }
    order
}

fn visit_goal(
    gid: u64,
    docs: &BTreeMap<u64, Value>,
    visited: &mut BTreeSet<u64>,
    order: &mut Vec<u64>,
) {
    if visited.contains(&gid) {
        return;
    }
    visited.insert(gid);
    if let Some(deps) = docs
        .get(&gid)
        .and_then(|d| d.get("depends_on"))
        .and_then(Value::as_array)
    {
        for dep in deps.iter().filter_map(Value::as_u64) {
            if docs.contains_key(&dep) {
                visit_goal(dep, docs, visited, order);
            }
        }
    }
    order.push(gid);
}

fn sort_items(items: &mut [Value]) {
    items.sort_by(|a, b| {
        let stage_rank = |v: &Value| -> u8 {
            if v.get("stage").and_then(Value::as_str) == Some("discovery") {
                0
            } else {
                1
            }
        };
        let rel_a = a
            .get("release")
            .and_then(|v| ReleaseId::parse(v).ok())
            .unwrap_or_else(|| ReleaseId::parse(&json!(1)).expect("1 valid"));
        let rel_b = b
            .get("release")
            .and_then(|v| ReleaseId::parse(v).ok())
            .unwrap_or_else(|| ReleaseId::parse(&json!(1)).expect("1 valid"));
        let pri_a = -a.get("priority").and_then(Value::as_i64).unwrap_or(0);
        let pri_b = -b.get("priority").and_then(Value::as_i64).unwrap_or(0);
        let gid_a = a.get("goal").and_then(Value::as_u64).unwrap_or(0);
        let gid_b = b.get("goal").and_then(Value::as_u64).unwrap_or(0);
        (stage_rank(a), rel_a, pri_a, gid_a).cmp(&(stage_rank(b), rel_b, pri_b, gid_b))
    });
}

/// Detects running leases whose `input_fp` changed between two portfolio evaluations.
pub fn live_input_changes(before: &Portfolio, after: &Portfolio) -> Vec<Value> {
    let mut changes = Vec::new();
    for item in &before.running {
        let gid = item.get("goal").and_then(Value::as_u64).unwrap_or(0);
        let node = item.get("node").and_then(Value::as_str).unwrap_or("");
        let old_fp = before
            .goals
            .get(&gid)
            .and_then(|g| g.nodes.get(node))
            .map(|n| n.input_fp.as_str());
        let new_fp = after
            .goals
            .get(&gid)
            .and_then(|g| g.nodes.get(node))
            .map(|n| n.input_fp.as_str());
        if old_fp.is_some() && old_fp != new_fp {
            changes.push(json!({
                "goal": gid,
                "node": node,
                "attempt": item["attempt"],
                "abandon": format!("zzzzops abandon {gid} {node} --attempt {}", item["attempt"]),
                "restart": format!("zzzzops start {gid} {node} --as {} --reclaim", item["holder"].as_str().unwrap_or("<holder>")),
            }));
        }
    }
    changes
}
