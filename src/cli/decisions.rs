//! Human decision and goal mutation CLI verbs: `answer`, `reopen`, `edit`.

use crate::canon::{iso, read_now};
use crate::cli::{eval_portfolio, load_json_file, load_repo_and_graphs, parse_goal_id, GlobalOpts};
use crate::engine::frontier::{evaluate_portfolio, live_input_changes};
use crate::error::{ErrorCode, Refused, Result};
use crate::fingerprint::question_fp;
use crate::git::store::write_goal_cas;
use crate::schema::goal::{validate_answer_file, validate_goal};
use clap::Args;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

#[derive(Debug, Clone, Args)]
pub struct AnswerArgs {
    pub goal: String,
    pub node: String,
    #[arg(long, help = "Expected question fingerprint fence")]
    pub fp: String,
    #[arg(long, help = "JSON answer payload file")]
    pub file: PathBuf,
}

#[derive(Debug, Clone, Args)]
pub struct ReopenArgs {
    pub goal: String,
    pub node: String,
    #[arg(long, help = "Reason for reopening")]
    pub note: String,
}

#[derive(Debug, Clone, Args)]
pub struct EditArgs {
    pub goals: Vec<String>,
    #[arg(long = "file", help = "JSON patch file(s)")]
    pub files: Vec<PathBuf>,
    #[arg(long = "set", help = "Inline PATH=JSON patch assignments")]
    pub sets: Vec<String>,
    #[arg(
        long = "base",
        help = "Expected goal commit SHA(s) to apply instead of dry-run"
    )]
    pub bases: Vec<String>,
}

pub fn run_answer(g: &GlobalOpts, args: AnswerArgs) -> Result<Value> {
    let gid = parse_goal_id(&args.goal)?;
    let (git, state, graphs) = load_repo_and_graphs(g, true)?;
    let doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?
        .clone();
    let gname = doc["graph"].as_str().unwrap_or("default");
    let graph = &graphs[gname];
    let portfolio = eval_portfolio(&state, &graphs, None)?;
    let ev = portfolio.goals[&gid]
        .nodes
        .get(&args.node)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("unknown node {}", args.node)))?;

    let is_human_node = ev.kind == "human";
    let is_blocked_human = ev.blocked
        && doc
            .get("records")
            .and_then(|r| r.get(&args.node))
            .and_then(|r| r.get("blocked"))
            .and_then(|b| b.get("waiting_for"))
            .and_then(Value::as_str)
            == Some("human");
    if !is_human_node && !is_blocked_human {
        return Err(Refused::new(
            ErrorCode::NotReady,
            format!("{} on G{gid} is not waiting for a human answer", args.node),
        ));
    }

    let prompt_file = graph.nodes[&args.node]
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    let phash = state
        .prompt_hashes
        .get(prompt_file)
        .map(String::as_str)
        .unwrap_or("");
    let extras = if is_blocked_human {
        doc["records"][&args.node]["blocked"].clone()
    } else {
        json!(ev.live_notes)
    };
    let expected_fp = question_fp(
        gid,
        &args.node,
        phash,
        &Value::Object(ev.inputs.clone()),
        &extras,
    );
    if expected_fp != args.fp {
        return Err(Refused::new(
            ErrorCode::FpMismatch,
            format!(
                "question fingerprint changed: expected {expected_fp}, got {}",
                args.fp
            ),
        )
        .with_details(json!({"expected_fp": expected_fp})));
    }

    let ans = load_json_file(&args.file, "answer")?;
    let aerrs = validate_answer_file(is_human_node && graph.is_review(&args.node), &ans);
    if !aerrs.is_empty() {
        return Err(Refused::new(ErrorCode::Validation, aerrs.join("; ")));
    }

    let mut next_doc = doc.clone();
    let now = read_now()?;
    if !next_doc.get("records").is_some_and(Value::is_object) {
        next_doc["records"] = Value::Object(Map::new());
    }
    let attempt = next_doc["records"]
        .get(&args.node)
        .and_then(|r| r.get("attempt"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1;

    if is_blocked_human {
        let mut decisions = next_doc
            .get("human_decisions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        decisions.push(json!({
            "node": args.node,
            "fp": expected_fp,
            "quote": ans["quote"],
            "decided_by": ans["decided_by"],
            "answered_at": iso(now),
        }));
        next_doc["human_decisions"] = Value::Array(decisions);
        next_doc["records"][&args.node] = json!({
            "status": "blocked",
            "ok": false,
            "attempt": attempt,
            "input_fp": ev.input_fp,
            "blocked": {
                "waiting_for": "agent",
                "instructions": format!("Human answered: {} (by {})", ans["quote"].as_str().unwrap_or(""), ans["decided_by"].as_str().unwrap_or("")),
            },
            "finished_at": iso(now),
        });
    } else {
        let decision = ans
            .get("decision")
            .and_then(Value::as_str)
            .unwrap_or("approved");
        let ok = decision == "approved";
        next_doc["records"][&args.node] = json!({
            "status": "done",
            "ok": ok,
            "attempt": attempt,
            "input_fp": ev.input_fp,
            "output": {
                "decision": decision,
                "quote": ans["quote"],
                "decided_by": ans["decided_by"],
                "summary": format!("{decision}: {}", ans["quote"].as_str().unwrap_or("")),
            },
            "findings": [],
            "finished_at": iso(now),
        });
    }

    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        gid,
        Some(&state.goal_tips[&gid]),
        &next_doc,
        "answer",
        &format!("answered {}", args.node),
    )?;
    Ok(json!({"ok": true, "goal": gid, "node": args.node, "commit": tip}))
}

pub fn run_reopen(g: &GlobalOpts, args: ReopenArgs) -> Result<Value> {
    let gid = parse_goal_id(&args.goal)?;
    let (git, state, _graphs) = load_repo_and_graphs(g, true)?;
    let mut doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?
        .clone();
    let rec = doc
        .get_mut("records")
        .and_then(Value::as_object_mut)
        .and_then(|m| m.get_mut(&args.node))
        .ok_or_else(|| {
            Refused::new(
                ErrorCode::NotFound,
                format!("no record for {} on G{gid}", args.node),
            )
        })?;
    rec["ok"] = json!(false);
    rec["reopened_note"] = json!(args.note);

    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        gid,
        Some(&state.goal_tips[&gid]),
        &doc,
        "reopen",
        &format!("reopened {}", args.node),
    )?;
    let _ = crate::engine::stability::reset_node_failures(&git.repo_root, gid, &args.node);
    Ok(json!({"ok": true, "goal": gid, "node": args.node, "commit": tip}))
}

pub fn run_edit(g: &GlobalOpts, args: EditArgs) -> Result<Value> {
    if args.goals.is_empty() {
        return Err(Refused::new(
            ErrorCode::Usage,
            "specify at least one goal id",
        ));
    }
    let goal_ids: Vec<u64> = args
        .goals
        .iter()
        .map(|s| parse_goal_id(s))
        .collect::<Result<Vec<_>>>()?;

    let apply = !args.bases.is_empty();
    if apply && args.bases.len() != goal_ids.len() {
        return Err(Refused::new(
            ErrorCode::Usage,
            "--base count must match goal count to apply edits",
        ));
    }

    let (git, mut after_state, graphs) = load_repo_and_graphs(g, apply)?;
    let before_portfolio = eval_portfolio(&after_state, &graphs, None)?;
    let patch = collect_patch(&args)?;

    for (idx, &gid) in goal_ids.iter().enumerate() {
        if apply
            && after_state.goal_tips.get(&gid).map(String::as_str) != Some(args.bases[idx].as_str())
        {
            return Err(Refused::new(
                ErrorCode::GoalChanged,
                format!("G{gid} changed since base {}", args.bases[idx]),
            ));
        }
        let doc = after_state
            .goals
            .get_mut(&gid)
            .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?;
        apply_patch_to_doc(doc, &patch)?;
    }

    for &gid in &goal_ids {
        let doc = &after_state.goals[&gid];
        let gname = doc["graph"].as_str().unwrap_or("default");
        let errs = validate_goal(doc, Some(&after_state.goals), graphs.get(gname));
        if !errs.is_empty() {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("G{gid}: {}", errs.join("; ")),
            ));
        }
    }

    let after_portfolio = evaluate_portfolio(&after_state, &graphs, read_now()?, None);
    let live_changes = live_input_changes(&before_portfolio, &after_portfolio);

    let mut commits = Map::new();
    if apply {
        for &gid in &goal_ids {
            let new_tip = write_goal_cas(
                &git,
                after_state.remote.as_deref(),
                gid,
                Some(&after_state.goal_tips[&gid]),
                &after_state.goals[&gid],
                "edit",
                &format!("edited G{gid}"),
            )?;
            commits.insert(gid.to_string(), Value::String(new_tip));
        }
    }

    Ok(json!({
        "ok": true,
        "preview": !apply,
        "goals": goal_ids,
        "commits": commits,
        "live_leases_on_changed_nodes": live_changes,
        "carried_findings": [],
    }))
}

fn collect_patch(args: &EditArgs) -> Result<Map<String, Value>> {
    let mut set_map = Map::new();
    for path in &args.files {
        let val = load_json_file(path, "edit")?;
        if let Some(s) = val.get("set").and_then(Value::as_object) {
            for (k, v) in s {
                set_map.insert(k.clone(), v.clone());
            }
        }
    }
    for expr in &args.sets {
        let (path, raw_json) = expr.split_once('=').ok_or_else(|| {
            Refused::new(
                ErrorCode::Usage,
                format!("--set expects PATH=JSON, got {expr:?}"),
            )
        })?;
        let val: Value = serde_json::from_str(raw_json).map_err(|e| {
            Refused::new(
                ErrorCode::Usage,
                format!("invalid JSON in --set {path}: {e}"),
            )
        })?;
        set_map.insert(path.trim().to_string(), val);
    }
    Ok(set_map)
}

fn apply_patch_to_doc(doc: &mut Value, set_map: &Map<String, Value>) -> Result<()> {
    let Some(obj) = doc.as_object_mut() else {
        return Err(Refused::new(
            ErrorCode::Validation,
            "goal must be an object",
        ));
    };
    for (dotted, val) in set_map {
        if let Some(rest) = dotted.strip_prefix("skip.") {
            if !obj.get("skip").is_some_and(Value::is_object) {
                obj.insert("skip".into(), Value::Object(Map::new()));
            }
            obj["skip"]
                .as_object_mut()
                .expect("obj")
                .insert(rest.to_string(), val.clone());
        } else {
            obj.insert(dotted.clone(), val.clone());
        }
    }
    Ok(())
}
