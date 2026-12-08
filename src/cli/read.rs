//! Read-only CLI verbs: `next`, `show`, and `validate`.

use crate::capabilities::{build_id, CAPABILITIES};
use crate::cli::{
    build_graphs, discover_git, eval_portfolio, load_repo_and_graphs, parse_goal_id, CliOutput,
    GlobalOpts,
};
use crate::engine::render::{render_next, render_show_json, render_show_text, render_validate};
use crate::error::{ErrorCode, Refused, Result};
use crate::ops::KNOWN_OPS;
use crate::schema::goal::validate_goal;
use crate::schema::policy::{missing_capabilities, policy_warnings, validate_policy};
use crate::schema::workflow::validate_workflow;
use clap::Args;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;

#[derive(Debug, Clone, Args)]
pub struct NextArgs {
    #[arg(long = "goal", help = "Filter to specific goal ID(s)")]
    pub goals: Vec<String>,
    #[arg(long, help = "Disable the 8,192-byte output cap")]
    pub all: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    pub goal: String,
    #[arg(long, help = "Show only one node")]
    pub node: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct ValidateArgs {
    pub goals: Vec<String>,
    #[arg(long, help = "Validate policy/workflow directory or repository")]
    pub policy: bool,
    #[arg(long, help = "Local .zzzops directory to validate directly")]
    pub dir: Option<PathBuf>,
}

pub fn run_next(g: &GlobalOpts, args: NextArgs) -> Result<Value> {
    let (_git, state, graphs) = load_repo_and_graphs(g, false)?;
    let filter: Option<BTreeSet<u64>> = if args.goals.is_empty() {
        None
    } else {
        let mut set = BTreeSet::new();
        for raw in &args.goals {
            set.insert(parse_goal_id(raw)?);
        }
        Some(set)
    };
    let portfolio = eval_portfolio(&state, &graphs, filter.as_ref())?;
    Ok(render_next(&portfolio, args.all))
}

pub fn run_show(g: &GlobalOpts, args: ShowArgs) -> Result<CliOutput> {
    let gid = parse_goal_id(&args.goal)?;
    let (_git, state, graphs) = load_repo_and_graphs(g, false)?;
    let doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?;
    let tip = state.goal_tips.get(&gid).map(String::as_str).unwrap_or("");
    let portfolio = eval_portfolio(&state, &graphs, None)?;
    if g.json {
        Ok(CliOutput::Json(render_show_json(
            gid,
            doc,
            tip,
            &portfolio,
            args.node.as_deref(),
        )))
    } else {
        Ok(CliOutput::Text(render_show_text(gid, doc, tip, &portfolio)))
    }
}

pub fn run_validate(g: &GlobalOpts, args: ValidateArgs) -> Result<Value> {
    if let Some(dir) = args.dir {
        return validate_local_dir(&dir);
    }
    let (_git, state, graphs) = load_repo_and_graphs(g, false)?;
    let mut warnings = Vec::new();
    let targets: Vec<u64> = if args.goals.is_empty() {
        state.goals.keys().copied().collect()
    } else {
        args.goals
            .iter()
            .map(|r| parse_goal_id(r))
            .collect::<Result<Vec<_>>>()?
    };

    for gid in targets {
        let doc = state
            .goals
            .get(&gid)
            .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?;
        let gname = doc["graph"].as_str().unwrap_or("default");
        let graph = graphs.get(gname);
        let errs = validate_goal(doc, Some(&state.goals), graph);
        if !errs.is_empty() {
            warnings.push(format!("G{gid}: {}", errs.join("; ")));
        }
    }

    let impact = if args.policy || g.policy_ref.is_some() {
        let p = eval_portfolio(&state, &graphs, None)?;
        Some(json!({
            "eligible_actions": p.actions.len(),
            "needs_human": p.needs_human.len(),
            "running": p.running.len(),
        }))
    } else {
        None
    };
    let _ = discover_git(g);
    Ok(render_validate(&state, warnings, impact))
}

fn validate_local_dir(dir: &PathBuf) -> Result<Value> {
    let pol_path = dir.join("POLICY.json");
    let wf_path = dir.join("workflow.json");
    let pol_bytes = std::fs::read(&pol_path).map_err(|e| {
        Refused::new(
            ErrorCode::NotBootstrapped,
            format!("cannot read {}: {e}", pol_path.display()),
        )
    })?;
    let pol: Value = serde_json::from_slice(&pol_bytes).map_err(|e| {
        Refused::new(
            ErrorCode::PolicyInvalid,
            format!("invalid POLICY.json: {e}"),
        )
    })?;
    let pol_errs = validate_policy(&pol);
    if !pol_errs.is_empty() {
        return Err(Refused::new(ErrorCode::PolicyInvalid, pol_errs.join("; ")));
    }
    let missing = missing_capabilities(&pol["settings"])
        .map_err(|e| Refused::new(ErrorCode::PolicyInvalid, e))?;
    if !missing.is_empty() {
        return Err(Refused::new(
            ErrorCode::EngineTooOld,
            format!("missing capabilities: {}", missing.join(", ")),
        )
        .with_details(json!({"missing": missing})));
    }
    let wf_bytes = std::fs::read(&wf_path).map_err(|e| {
        Refused::new(
            ErrorCode::PolicyInvalid,
            format!("cannot read {}: {e}", wf_path.display()),
        )
    })?;
    let wf: Value = serde_json::from_slice(&wf_bytes).map_err(|e| {
        Refused::new(
            ErrorCode::PolicyInvalid,
            format!("invalid workflow.json: {e}"),
        )
    })?;
    let wf_errs = validate_workflow(
        &wf,
        Some(&pol),
        |p| dir.join("prompts").join(p).exists(),
        KNOWN_OPS,
    );
    if !wf_errs.is_empty() {
        return Err(Refused::new(ErrorCode::PolicyInvalid, wf_errs.join("; ")));
    }
    let _ = build_graphs(&wf)?;
    Ok(json!({
        "ok": true,
        "dir": dir,
        "engine": {
            "build": build_id(),
            "capabilities": CAPABILITIES,
        },
        "warnings": policy_warnings(&pol),
    }))
}
