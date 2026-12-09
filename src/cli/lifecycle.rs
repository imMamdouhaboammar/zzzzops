//! Lifecycle CLI verbs: `new`, `start`, `submit`, `renew`, `abandon`.

use crate::canon::{hash_value, iso, read_now};
use crate::cli::{eval_portfolio, load_json_file, load_repo_and_graphs, parse_goal_id, GlobalOpts};
use crate::engine::card::build_task_card;
use crate::engine::frontier::evaluate_portfolio;
use crate::engine::records::{check_responses, process_findings, validate_filter_verdicts};
use crate::engine::stability::{
    check_budget, check_crash_loop, enforce_independence, record_node_failure, reset_node_failures,
};
use crate::error::{ErrorCode, Refused, Result};
use crate::git::atomic_write;
use crate::git::leases::format_lease_message;
use crate::git::store::{
    delete_lease_cas, find_request_key, write_goal_cas, write_lease_cas, RepoState,
};
use crate::git::worktree::{
    changed_code_paths, code_tree_without_reviews, compute_change_id, ensure_worktree,
    verify_preserved_test_scope, worktree_path,
};
use crate::ops::{goal_base_commit, run_op, OpContext};
use crate::release_id::ReleaseId;
use crate::schema::goal::{validate_blocked_file, validate_new_file, validate_submit_output};
use crate::schema::{holder_re, REVIEW_PATH};
use clap::Args;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Args)]
pub struct NewArgs {
    #[arg(long, help = "JSON file describing the new goal")]
    pub file: PathBuf,
}

#[derive(Debug, Clone, Args)]
pub struct StartArgs {
    pub goal: String,
    pub node: String,
    #[arg(long = "as", help = "Worker holder identity (<provider>:<label>)")]
    pub holder: String,
    #[arg(long, help = "Reclaim an expired or abandoned lease")]
    pub reclaim: bool,
    #[arg(long, help = "Force takeover of an active lease")]
    pub force: bool,
}

#[derive(Debug, Clone, Args)]
pub struct SubmitArgs {
    pub goal: String,
    pub node: String,
    #[arg(long)]
    pub attempt: u64,
    #[arg(long = "as")]
    pub holder: String,
    #[arg(long, help = "JSON output file")]
    pub output: Option<PathBuf>,
    #[arg(long, help = "JSON blocked question/instructions file")]
    pub blocked: Option<PathBuf>,
    #[arg(long, help = "Markdown artifact file copied into .zzzops/reviews/")]
    pub artifact: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
pub struct RenewArgs {
    pub goal: String,
    pub node: String,
    #[arg(long)]
    pub attempt: u64,
}

#[derive(Debug, Clone, Args)]
pub struct AbandonArgs {
    pub goal: String,
    pub node: String,
    #[arg(long)]
    pub attempt: u64,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub note: Option<String>,
}

pub fn run_new(g: &GlobalOpts, args: NewArgs) -> Result<Value> {
    let (git, state, graphs) = load_repo_and_graphs(g, true)?;
    let spec = load_json_file(&args.file, "new goal")?;
    let errs = validate_new_file(&spec);
    if !errs.is_empty() {
        return Err(Refused::new(ErrorCode::Validation, errs.join("; ")));
    }

    let req_key = spec
        .get("request_key")
        .and_then(Value::as_str)
        .map(String::from)
        .unwrap_or_else(|| {
            let basis = json!({
                "title": spec["title"],
                "spec": spec["spec"],
                "depends_on": spec.get("depends_on").cloned().unwrap_or_else(|| json!([])),
            });
            format!("sha256:{}", hash_value(&basis))
        });

    let hits = find_request_key(&state.goals, &req_key);
    if let Some(&existing_id) = hits.first() {
        let existing = &state.goals[&existing_id];
        if existing["title"] != spec["title"] || existing["spec"] != spec["spec"] {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!(
                    "request_key {req_key:?} reused with different title or spec on G{existing_id}"
                ),
            ));
        }
        return Ok(json!({
            "ok": true,
            "goal": existing_id,
            "commit": state.goal_tips[&existing_id],
            "created": {"id": existing_id, "recovered": true, "request_key": req_key},
            "next_action": format!("zzzzops start {existing_id} design --as <holder>"),
        }));
    }

    let first_id = state.policy["settings"]["goals"]["first_id"]
        .as_u64()
        .unwrap_or(1);
    let next_id = state
        .goals
        .keys()
        .max()
        .map(|m| m + 1)
        .unwrap_or(first_id)
        .max(first_id);

    let default_rel = ReleaseId::parse(&state.policy["settings"]["releases"]["current"])?;
    let rel = if let Some(r) = spec.get("release") {
        ReleaseId::parse(r)?.to_json_value()
    } else {
        default_rel.to_json_value()
    };

    let deps: Vec<u64> = spec
        .get("depends_on")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    for d in &deps {
        if !state.goals.contains_key(d) {
            return Err(Refused::new(
                ErrorCode::NotFound,
                format!("dependency G{d} does not exist"),
            ));
        }
    }

    let mut skips = Map::new();
    if let Some(arr) = spec.get("skip").and_then(Value::as_array) {
        for s in arr.iter().filter_map(Value::as_str) {
            skips.insert(s.to_string(), json!("requested at creation"));
        }
    }

    let graph_name = spec
        .get("graph")
        .and_then(Value::as_str)
        .unwrap_or("default");
    if !graphs.contains_key(graph_name) {
        return Err(Refused::new(
            ErrorCode::Validation,
            format!("unknown graph '{graph_name}'"),
        ));
    }

    let schema_ver = if spec.get("flow").is_some() { 2 } else { 1 };
    let doc = json!({
        "schema": schema_ver,
        "id": next_id,
        "title": spec["title"],
        "spec": spec["spec"],
        "graph": graph_name,
        "state": "open",
        "priority": spec.get("priority").and_then(Value::as_i64).unwrap_or(0),
        "release": rel,
        "depends_on": deps,
        "skip": skips,
        "links": spec.get("links").cloned().unwrap_or_else(|| json!({})),
        "request_key": req_key,
        "records": {},
        "created_at": iso(read_now()?),
    });

    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        next_id,
        None,
        &doc,
        "new",
        &format!("created G{next_id}"),
    )?;

    Ok(json!({
        "ok": true,
        "goal": next_id,
        "commit": tip,
        "created": {"id": next_id, "recovered": false, "request_key": req_key},
        "next_action": format!("zzzzops start {next_id} design --as <holder>"),
    }))
}

pub fn run_start(g: &GlobalOpts, args: StartArgs) -> Result<Value> {
    if !holder_re().is_match(&args.holder) {
        return Err(Refused::new(
            ErrorCode::Validation,
            format!(
                "invalid holder {:?}; expected <provider>:<label>",
                args.holder
            ),
        ));
    }
    let gid = parse_goal_id(&args.goal)?;
    let (git, state, graphs) = load_repo_and_graphs(g, true)?;
    let doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?
        .clone();
    check_goal_writable(&doc)?;

    let gname = doc["graph"].as_str().unwrap_or("default");
    let graph = graphs
        .get(gname)
        .ok_or_else(|| Refused::new(ErrorCode::PolicyInvalid, format!("unknown graph {gname}")))?;
    let portfolio = eval_portfolio(&state, &graphs, None)?;
    let ge = &portfolio.goals[&gid];
    let ev = ge
        .nodes
        .get(&args.node)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("unknown node {}", args.node)))?;
    let reason = ev.start_reason.ok_or_else(|| {
        Refused::new(
            ErrorCode::NotReady,
            format!("node {} on G{gid} is not eligible to start", args.node),
        )
    })?;

    let now = read_now()?;
    let existing_lease = state.leases.get(&(gid, args.node.clone()));
    if let Some(l) = existing_lease {
        if !l.is_expired(now) && !args.force {
            return Err(Refused::new(
                ErrorCode::LeaseHeld,
                format!("node {} on G{gid} is held by {}", args.node, l.holder),
            ));
        }
        if l.is_expired(now) && !args.reclaim && !args.force {
            return Err(Refused::new(
                ErrorCode::LeaseHeld,
                format!(
                    "node {} has an expired/abandoned lease; pass --reclaim",
                    args.node
                ),
            ));
        }
    } else if args.reclaim {
        return Err(Refused::new(
            ErrorCode::NotFound,
            "no existing lease to --reclaim",
        ));
    }

    let max_workers = state.policy["settings"]["parallelism"]["max_workers"]
        .as_u64()
        .unwrap_or(10) as usize;
    let active_count = state.leases.values().filter(|l| !l.is_expired(now)).count();
    if existing_lease.is_none_or(|l| l.is_expired(now)) && active_count >= max_workers {
        return Err(Refused::new(
            ErrorCode::Capacity,
            format!("active worker capacity reached ({active_count}/{max_workers})"),
        ));
    }

    let prev_attempt = doc
        .get("records")
        .and_then(|r| r.get(&args.node))
        .and_then(|r| r.get("attempt"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let lease_attempt = existing_lease.map(|l| l.attempt).unwrap_or(0);
    let attempt = prev_attempt.max(lease_attempt) + 1;

    enforce_independence(graph, &state.policy, &doc, &args.node, &args.holder)?;
    check_budget(&state.policy, &doc, &args.node, attempt)?;
    if !args.force {
        check_crash_loop(&git.repo_root, &state.policy, gid, &args.node)?;
    }

    let ttl_secs = state.policy["settings"]["leases"]["ttl_minutes"]
        .as_i64()
        .unwrap_or(120)
        * 60;
    let fp_parts_map: Map<String, Value> = ev
        .fp_parts
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let prompt_file = graph.nodes[&args.node]
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    let prompt_hash = state.prompt_hashes.get(prompt_file).map(String::as_str);

    let wt_str = if ev.kind == "agent" {
        let wt = ensure_worktree(&git, gid, &state.integration_tip)?;
        Some(wt.to_string_lossy().to_string())
    } else {
        None
    };

    let lmsg = format_lease_message(
        "lease",
        gid,
        &args.node,
        attempt,
        &args.holder,
        reason,
        ttl_secs,
        wt_str.as_deref(),
        &ev.input_fp,
        &fp_parts_map,
        prompt_hash,
        None,
    );
    let lease_tip = write_lease_cas(
        &git,
        state.remote.as_deref(),
        gid,
        &args.node,
        existing_lease.map(|l| l.tip.as_str()),
        &lmsg,
    )?;

    if ev.kind == "op" {
        let op_name = graph.nodes[&args.node]["op"].as_str().unwrap_or("");
        let ctx = OpContext {
            git: &git,
            state: &state,
            goal_id: gid,
            doc: &doc,
            node: &args.node,
            eval: ev,
            attempt,
        };
        let outcome = run_op(op_name, &ctx)?;
        let mut next_doc = doc.clone();
        let rec = json!({
            "status": "done",
            "ok": outcome.ok,
            "attempt": attempt,
            "holder": args.holder,
            "reason": reason,
            "input_fp": ev.input_fp,
            "fp_parts": fp_parts_map,
            "output": outcome.output,
            "findings": outcome.findings,
            "finished_at": iso(read_now()?),
        });
        ensure_records_obj(&mut next_doc).insert(args.node.clone(), rec);
        if outcome.ok && graph.terminal.contains(&args.node) {
            next_doc["state"] = Value::String("closed".into());
            next_doc["closed"] = Value::String(iso(read_now()?));
        }
        let goal_tip = write_goal_cas(
            &git,
            state.remote.as_deref(),
            gid,
            Some(&state.goal_tips[&gid]),
            &next_doc,
            "op",
            &format!(
                "{} completed ({})",
                args.node,
                if outcome.ok { "ok" } else { "failed" }
            ),
        )?;
        delete_lease_cas(&git, state.remote.as_deref(), gid, &args.node, &lease_tip)?;
        if outcome.ok {
            let _ = reset_node_failures(&git.repo_root, gid, &args.node);
        } else {
            let _ = record_node_failure(&git.repo_root, gid, &args.node, "op_failed");
        }
        return Ok(json!({
            "ok": true,
            "goal": gid,
            "node": args.node,
            "attempt": attempt,
            "op_ok": outcome.ok,
            "commit": goal_tip,
            "output": outcome.output,
        }));
    }

    Ok(build_task_card(
        gid,
        &doc,
        graph,
        &state,
        ev,
        attempt,
        &args.holder,
        reason,
        wt_str.as_deref(),
    ))
}

pub fn run_submit(g: &GlobalOpts, args: SubmitArgs) -> Result<Value> {
    if args.output.is_some() == args.blocked.is_some() {
        return Err(Refused::new(
            ErrorCode::Usage,
            "specify exactly one of --output or --blocked",
        ));
    }
    let gid = parse_goal_id(&args.goal)?;
    let (git, state, graphs) = load_repo_and_graphs(g, true)?;
    let doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?
        .clone();
    check_goal_writable(&doc)?;

    let lease = state.leases.get(&(gid, args.node.clone())).ok_or_else(|| {
        Refused::new(
            ErrorCode::ClaimLost,
            format!("no active lease for G{gid} {}", args.node),
        )
    })?;
    let now = read_now()?;
    if lease.abandoned
        || lease.is_expired(now)
        || lease.attempt != args.attempt
        || lease.holder != args.holder
    {
        return Err(Refused::new(
            ErrorCode::ClaimLost,
            "lease no longer valid for this holder and attempt",
        ));
    }

    let gname = doc["graph"].as_str().unwrap_or("default");
    let graph = &graphs[gname];
    let portfolio = eval_portfolio(&state, &graphs, None)?;
    let ev = &portfolio.goals[&gid].nodes[&args.node];

    let mut next_doc = doc.clone();
    let fp_parts_map: Map<String, Value> = ev
        .fp_parts
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    if let Some(blocked_path) = &args.blocked {
        let bval = load_json_file(blocked_path, "blocked")?;
        let berrs = validate_blocked_file(&bval);
        if !berrs.is_empty() {
            return Err(Refused::new(ErrorCode::Validation, berrs.join("; ")));
        }
        let rec = json!({
            "status": "blocked",
            "ok": false,
            "attempt": args.attempt,
            "holder": args.holder,
            "reason": lease.reason,
            "input_fp": ev.input_fp,
            "fp_parts": fp_parts_map,
            "blocked": bval,
            "finished_at": iso(now),
        });
        ensure_records_obj(&mut next_doc).insert(args.node.clone(), rec);
        let tip = write_goal_cas(
            &git,
            state.remote.as_deref(),
            gid,
            Some(&state.goal_tips[&gid]),
            &next_doc,
            "submit",
            &format!("{} blocked", args.node),
        )?;
        delete_lease_cas(&git, state.remote.as_deref(), gid, &args.node, &lease.tip)?;
        return Ok(
            json!({"ok": true, "goal": gid, "node": args.node, "status": "blocked", "commit": tip}),
        );
    }

    let out_path = args.output.as_ref().expect("checked mutually exclusive");
    let mut out_val = load_json_file(out_path, "submit output")?;
    fill_implicit_checkpoints(&git, &state, gid, graph, &args.node, &mut out_val, &doc)?;
    if let Some(art_path) = &args.artifact {
        stage_artifact(&git, gid, &args.node, args.attempt, art_path, &mut out_val)?;
    }

    let oerrs = validate_submit_output(graph, &args.node, &out_val);
    if !oerrs.is_empty() {
        return Err(Refused::new(ErrorCode::Validation, oerrs.join("; ")));
    }
    if !ev.live_corrections.is_empty() {
        let resp_map = out_val
            .get("responses")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        check_responses(&resp_map, &ev.live_corrections)?;
        resolve_upstream_fixed_findings(graph, &args.node, &resp_map, &mut next_doc);
    }
    if let Some(verdicts) = out_val.get("verdicts").and_then(Value::as_object) {
        let cands = collect_filter_candidates(&doc, graph, &args.node);
        validate_filter_verdicts(verdicts, &cands)?;
    }

    let given_findings = out_val
        .get("findings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let prior_rec = doc.get("records").and_then(|r| r.get(&args.node));
    let decision = out_val.get("decision").and_then(Value::as_str);
    let (findings, ok) = process_findings(
        graph,
        &doc,
        &args.node,
        prior_rec,
        &given_findings,
        args.attempt,
        decision,
    )?;

    let prev_corr_runs = prior_rec
        .and_then(|r| r.get("correction_runs"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let corr_runs = prev_corr_runs + if ev.live_corrections.is_empty() { 0 } else { 1 };

    let rec = json!({
        "status": "done",
        "ok": ok,
        "attempt": args.attempt,
        "holder": args.holder,
        "reason": lease.reason,
        "correction_runs": corr_runs,
        "input_fp": ev.input_fp,
        "fp_parts": fp_parts_map,
        "output": out_val,
        "findings": findings,
        "finished_at": iso(now),
    });
    ensure_records_obj(&mut next_doc).insert(args.node.clone(), rec);
    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        gid,
        Some(&state.goal_tips[&gid]),
        &next_doc,
        "submit",
        &format!("{} done", args.node),
    )?;
    delete_lease_cas(&git, state.remote.as_deref(), gid, &args.node, &lease.tip)?;
    let _ = reset_node_failures(&git.repo_root, gid, &args.node);

    Ok(json!({
        "ok": true,
        "goal": gid,
        "node": args.node,
        "attempt": args.attempt,
        "node_ok": ok,
        "commit": tip,
    }))
}

pub fn run_renew(g: &GlobalOpts, args: RenewArgs) -> Result<Value> {
    let gid = parse_goal_id(&args.goal)?;
    let (git, state, graphs) = load_repo_and_graphs(g, true)?;
    let lease = state
        .leases
        .get(&(gid, args.node.clone()))
        .ok_or_else(|| Refused::new(ErrorCode::ClaimLost, "lease not found"))?;
    let now = read_now()?;
    if lease.is_expired(now) || lease.attempt != args.attempt {
        return Err(Refused::new(
            ErrorCode::ClaimLost,
            "lease expired or attempt mismatch",
        ));
    }
    let portfolio = evaluate_portfolio(&state, &graphs, now, None);
    let current_fp = portfolio
        .goals
        .get(&gid)
        .and_then(|ge| ge.nodes.get(&args.node))
        .map(|n| n.input_fp.clone())
        .unwrap_or_else(|| lease.input_fp.clone());
    let inputs_changed = current_fp != lease.input_fp;

    let msg = format_lease_message(
        "renew",
        gid,
        &args.node,
        lease.attempt,
        &lease.holder,
        &lease.reason,
        lease.timeout,
        lease.work.as_deref(),
        &lease.input_fp,
        &lease.fp_parts,
        lease.prompt.as_deref(),
        None,
    );
    let new_tip = write_lease_cas(
        &git,
        state.remote.as_deref(),
        gid,
        &args.node,
        Some(&lease.tip),
        &msg,
    )?;

    Ok(json!({
        "ok": true,
        "goal": gid,
        "node": args.node,
        "attempt": args.attempt,
        "inputs_changed": inputs_changed,
        "tip": new_tip,
    }))
}

pub fn run_abandon(g: &GlobalOpts, args: AbandonArgs) -> Result<Value> {
    let gid = parse_goal_id(&args.goal)?;
    let (git, state, _graphs) = load_repo_and_graphs(g, true)?;
    let lease = state
        .leases
        .get(&(gid, args.node.clone()))
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, "lease not found"))?;
    if !args.force && lease.attempt != args.attempt {
        return Err(Refused::new(
            ErrorCode::ClaimLost,
            "attempt mismatch (pass --force to override)",
        ));
    }
    let msg = format_lease_message(
        "abandon",
        gid,
        &args.node,
        lease.attempt,
        &lease.holder,
        &lease.reason,
        lease.timeout,
        lease.work.as_deref(),
        &lease.input_fp,
        &lease.fp_parts,
        lease.prompt.as_deref(),
        None,
    );
    let fail_reason = args.note.as_deref().unwrap_or("abandoned");
    let _ = record_node_failure(&git.repo_root, gid, &args.node, fail_reason);
    let new_tip = write_lease_cas(
        &git,
        state.remote.as_deref(),
        gid,
        &args.node,
        Some(&lease.tip),
        &msg,
    )?;
    Ok(json!({
        "ok": true,
        "goal": gid,
        "node": args.node,
        "attempt": lease.attempt,
        "tip": new_tip,
        "restart": format!("zzzzops start {gid} {} --as {} --reclaim", args.node, lease.holder),
    }))
}

fn check_goal_writable(doc: &Value) -> Result<()> {
    match doc.get("state").and_then(Value::as_str) {
        Some("held") => Err(Refused::new(ErrorCode::GoalHeld, "goal is held")),
        Some("closed") => Err(Refused::new(ErrorCode::GoalClosed, "goal is closed")),
        _ => Ok(()),
    }
}

fn ensure_records_obj(doc: &mut Value) -> &mut Map<String, Value> {
    if !doc.get("records").is_some_and(Value::is_object) {
        doc["records"] = Value::Object(Map::new());
    }
    doc["records"].as_object_mut().expect("records is object")
}

fn resolve_upstream_fixed_findings(
    graph: &crate::schema::workflow::Graph,
    node: &str,
    resp_map: &Map<String, Value>,
    next_doc: &mut Value,
) {
    let Some(node_pos) = graph.order.iter().position(|n| n == node) else {
        return;
    };
    let fixed_ids: BTreeSet<&str> = resp_map
        .iter()
        .filter_map(|(fid, val)| {
            val.as_str()
                .filter(|s| s.starts_with("fixed: "))
                .map(|_| fid.as_str())
        })
        .collect();
    if fixed_ids.is_empty() {
        return;
    }
    let Some(records) = next_doc.get_mut("records").and_then(Value::as_object_mut) else {
        return;
    };
    for (pos, carrier) in graph.order.iter().enumerate() {
        if pos >= node_pos && graph.is_review(carrier) {
            continue;
        }
        let Some(findings) = records
            .get_mut(carrier)
            .and_then(|rec| rec.get_mut("findings"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for f in findings.iter_mut() {
            let is_open = f.get("status").and_then(Value::as_str) == Some("open");
            let is_fixed = f
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|fid| fixed_ids.contains(fid));
            if is_open && is_fixed {
                f["status"] = Value::String("resolved".into());
            }
        }
    }
}

fn fill_implicit_checkpoints(
    git: &crate::git::runner::Git,
    state: &RepoState,
    gid: u64,
    graph: &crate::schema::workflow::Graph,
    node: &str,
    out_val: &mut Value,
    doc: &Value,
) -> Result<()> {
    let wt = worktree_path(git, gid);
    let out_types = graph.node_output_types(node);
    let Some(obj) = out_val.as_object_mut() else {
        return Ok(());
    };
    let base_commit = goal_base_commit(doc, &state.integration_tip);

    for (name, typ) in out_types {
        if typ != "checkpoint" {
            continue;
        }
        let commit = obj
            .get(&name)
            .and_then(|v| v.get("commit"))
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| {
                git.run_in(&wt, &["rev-parse", "HEAD"], None, &[])
                    .ok()
                    .map(|o| o.stdout_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| base_commit.to_string())
            });
        let tree = code_tree_without_reviews(git, &commit)?;
        let change = compute_change_id(git, base_commit, &tree)?;
        if node == "test_design" {
            let prior_frozen: BTreeSet<String> = doc
                .get("records")
                .and_then(|r| r.get("test_design"))
                .and_then(|t| t.get("preserved_tests"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let cand = changed_code_paths(git, base_commit, &commit)?;
            let excl: BTreeSet<String> = obj
                .get("scope_selection")
                .and_then(|s| s.get("excluded"))
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let _ = verify_preserved_test_scope(&prior_frozen, &cand, &excl)?;
        }
        obj.insert(
            name,
            json!({
                "commit": commit,
                "base": base_commit,
                "tree": tree,
                "change": change,
            }),
        );
    }
    Ok(())
}

fn stage_artifact(
    git: &crate::git::runner::Git,
    gid: u64,
    node: &str,
    attempt: u64,
    src_path: &PathBuf,
    out_val: &mut Value,
) -> Result<()> {
    let bytes = std::fs::read(src_path).map_err(|e| {
        Refused::new(
            ErrorCode::Usage,
            format!("cannot read artifact {}: {e}", src_path.display()),
        )
    })?;
    let wt = worktree_path(git, gid);
    let rel = format!("{REVIEW_PATH}/g{gid}/{node}-{attempt}.md");
    let dest = wt.join(&rel);
    atomic_write(&dest, &bytes)?;
    if wt.exists() {
        let add_out = git.run_in(&wt, &["add", "-f", &rel], None, &[])?;
        if add_out.rc == 0 {
            let msg = format!("docs(zzzops): stage {node} artifact (G{gid})");
            let _ = git.run_in(&wt, &["commit", "-m", &msg], None, &[]);
        }
    }
    let blob = git.hash_blob(&bytes)?;
    if let Some(obj) = out_val.as_object_mut() {
        obj.insert("doc".into(), json!({"path": rel, "blob": blob}));
    }
    Ok(())
}

fn collect_filter_candidates(
    doc: &Value,
    graph: &crate::schema::workflow::Graph,
    filter_node: &str,
) -> Vec<Value> {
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

#[allow(dead_code)]
fn _keep_btreemap_import(_: BTreeMap<String, Value>) {}
