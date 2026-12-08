//! Release-line and hotfix CLI verbs: `release cut|insert|forward-port`, `hotfix start`.

use crate::canon::iso;
use crate::canon::read_now;
use crate::cli::{load_json_file, load_repo_and_graphs, GlobalOpts};
use crate::error::{ErrorCode, Refused, Result};
use crate::git::store::write_goal_cas;
use crate::release_id::ReleaseId;
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Clone, Args)]
pub struct ReleaseArgs {
    #[command(subcommand)]
    pub action: ReleaseCmd,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ReleaseCmd {
    /// Cut a release branch from integration and create its line goal.
    Cut {
        target: String,
        #[arg(long)]
        answer: PathBuf,
    },
    /// Preview or insert an isolated maintenance release from a prior finished release.
    Insert {
        target: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        answer: Option<PathBuf>,
    },
    /// Start a forward-port goal from a finished release to a destination branch.
    ForwardPort {
        source: String,
        #[arg(long)]
        to: String,
    },
}

#[derive(Debug, Clone, Args)]
pub struct HotfixArgs {
    #[command(subcommand)]
    pub action: HotfixCmd,
}

#[derive(Debug, Clone, Subcommand)]
pub enum HotfixCmd {
    /// Start a hotfix line branch from the production branch.
    Start {
        name: String,
        #[arg(long)]
        answer: PathBuf,
    },
}

pub fn run_release(g: &GlobalOpts, args: ReleaseArgs) -> Result<Value> {
    match args.action {
        ReleaseCmd::Cut { target, answer } => cut_release(g, &target, &answer),
        ReleaseCmd::Insert {
            target,
            from,
            answer,
        } => insert_release(g, &target, &from, answer.as_ref()),
        ReleaseCmd::ForwardPort { source, to } => forward_port(g, &source, &to),
    }
}

pub fn run_hotfix(g: &GlobalOpts, args: HotfixArgs) -> Result<Value> {
    match args.action {
        HotfixCmd::Start { name, answer } => start_hotfix(g, &name, &answer),
    }
}

fn require_branching(policy: &Value) -> Result<(String, String, String)> {
    let br = policy["settings"].get("branching").ok_or_else(|| {
        Refused::new(
            ErrorCode::PolicyInvalid,
            "settings.branching must be configured for release/hotfix lines",
        )
    })?;
    let prod = br["production_branch"]
        .as_str()
        .unwrap_or("production")
        .to_string();
    let rel_pref = br["release_prefix"]
        .as_str()
        .unwrap_or("release/")
        .to_string();
    let hot_pref = br["hotfix_prefix"]
        .as_str()
        .unwrap_or("hotfix/")
        .to_string();
    Ok((prod, rel_pref, hot_pref))
}

fn cut_release(g: &GlobalOpts, target: &str, answer_path: &PathBuf) -> Result<Value> {
    let rel = ReleaseId::parse_str(target)?;
    let (git, state, _) = load_repo_and_graphs(g, true)?;
    let (_prod, rel_pref, _) = require_branching(&state.policy)?;
    let ans = load_json_file(answer_path, "release answer")?;
    if ans.get("decision").and_then(Value::as_str) != Some("approved") {
        return Err(Refused::new(
            ErrorCode::Validation,
            "release cut requires decision: approved",
        ));
    }
    let branch = format!("{rel_pref}{rel}");
    let rname = format!("refs/heads/{branch}");
    if let Some(existing) = state.goals.values().find(|d| {
        d.get("flow")
            .and_then(|f| f.get("branch"))
            .and_then(Value::as_str)
            == Some(&branch)
    }) {
        let gid = existing["id"].as_u64().unwrap_or(0);
        return Ok(json!({
            "ok": true,
            "goal": gid,
            "branch": branch,
            "created": {"id": gid, "recovered": true},
        }));
    }
    git.update_ref_cas(&rname, &state.integration_tip, None)?;
    let gid = next_goal_id(&state);
    let doc = line_goal_doc(
        gid,
        &format!("Release {rel}"),
        "release",
        rel.to_json_value(),
        &branch,
        &state.integration_branch,
        &state.integration_tip,
        &ans,
    )?;
    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        gid,
        None,
        &doc,
        "release-cut",
        &format!("cut {branch}"),
    )?;
    Ok(json!({
        "ok": true,
        "goal": gid,
        "branch": branch,
        "commit": tip,
        "created": {"id": gid, "recovered": false},
    }))
}

fn insert_release(
    g: &GlobalOpts,
    target: &str,
    from: &str,
    answer_path: Option<&PathBuf>,
) -> Result<Value> {
    let target_rel = ReleaseId::parse_str(target)?;
    let from_rel = ReleaseId::parse_str(from)?;
    let (git, state, _) = load_repo_and_graphs(g, answer_path.is_some())?;
    let (_prod, rel_pref, _) = require_branching(&state.policy)?;
    let src_branch = format!("{rel_pref}{from_rel}");
    let src_tip = git
        .rev_parse_opt(&format!("refs/heads/{src_branch}"))?
        .ok_or_else(|| {
            Refused::new(
                ErrorCode::NotFound,
                format!("source release branch {src_branch} not found"),
            )
        })?;
    let dest_branch = format!("{rel_pref}{target_rel}");
    if answer_path.is_none() {
        return Ok(json!({
            "ok": true,
            "preview": true,
            "target": target_rel.to_json_value(),
            "from": from_rel.to_json_value(),
            "branch": dest_branch,
            "source_tip": src_tip,
            "answer_template": {"decision": "approved", "quote": "<approve insert>", "decided_by": "<name>"},
        }));
    }
    let ans = load_json_file(answer_path.expect("some"), "insert answer")?;
    git.update_ref_cas(&format!("refs/heads/{dest_branch}"), &src_tip, None)?;
    let gid = next_goal_id(&state);
    let doc = line_goal_doc(
        gid,
        &format!("Insert maintenance release {target_rel}"),
        "release",
        target_rel.to_json_value(),
        &dest_branch,
        &src_branch,
        &src_tip,
        &ans,
    )?;
    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        gid,
        None,
        &doc,
        "release-insert",
        &format!("inserted {dest_branch}"),
    )?;
    Ok(json!({"ok": true, "goal": gid, "branch": dest_branch, "commit": tip}))
}

fn forward_port(g: &GlobalOpts, source: &str, to: &str) -> Result<Value> {
    let src_rel = ReleaseId::parse_str(source)?;
    let (git, state, _) = load_repo_and_graphs(g, true)?;
    let gid = next_goal_id(&state);
    let now = iso(read_now()?);
    let doc = json!({
        "schema": 2,
        "id": gid,
        "title": format!("Forward-port release {src_rel} to {to}"),
        "spec": format!("Forward-port finished release {src_rel} into {to}."),
        "graph": "forward_port",
        "state": "open",
        "priority": 0,
        "release": src_rel.to_json_value(),
        "depends_on": [],
        "skip": {},
        "links": {},
        "flow": {"line": "forward_port", "from": src_rel.to_json_value(), "to": to},
        "records": {},
        "created_at": now,
    });
    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        gid,
        None,
        &doc,
        "forward-port",
        &format!("created G{gid}"),
    )?;
    Ok(json!({"ok": true, "goal": gid, "commit": tip}))
}

fn start_hotfix(g: &GlobalOpts, name: &str, answer_path: &PathBuf) -> Result<Value> {
    let (git, state, _) = load_repo_and_graphs(g, true)?;
    let (prod, _, hot_pref) = require_branching(&state.policy)?;
    let ans = load_json_file(answer_path, "hotfix answer")?;
    let branch = format!("{hot_pref}{name}");
    if state.goals.values().any(|d| {
        d.get("flow")
            .and_then(|f| f.get("branch"))
            .and_then(Value::as_str)
            == Some(&branch)
            && d.get("state").and_then(Value::as_str) == Some("closed")
    }) {
        return Err(Refused::new(
            ErrorCode::Validation,
            format!("finished hotfix {name:?} cannot be reused; pick a new name"),
        ));
    }
    let prod_tip = git
        .rev_parse_opt(&format!("refs/heads/{prod}"))?
        .unwrap_or_else(|| state.integration_tip.clone());
    git.update_ref_cas(&format!("refs/heads/{branch}"), &prod_tip, None)?;
    let gid = next_goal_id(&state);
    let doc = line_goal_doc(
        gid,
        &format!("Hotfix {name}"),
        "hotfix",
        state.policy["settings"]["releases"]["current"].clone(),
        &branch,
        &prod,
        &prod_tip,
        &ans,
    )?;
    let tip = write_goal_cas(
        &git,
        state.remote.as_deref(),
        gid,
        None,
        &doc,
        "hotfix-start",
        &format!("started {branch}"),
    )?;
    Ok(json!({"ok": true, "goal": gid, "branch": branch, "commit": tip}))
}

fn next_goal_id(state: &crate::git::store::RepoState) -> u64 {
    let first_id = state.policy["settings"]["goals"]["first_id"]
        .as_u64()
        .unwrap_or(1);
    state
        .goals
        .keys()
        .max()
        .map(|m| m + 1)
        .unwrap_or(first_id)
        .max(first_id)
}

#[allow(clippy::too_many_arguments)]
fn line_goal_doc(
    gid: u64,
    title: &str,
    line_kind: &str,
    release: Value,
    branch: &str,
    from_branch: &str,
    cut_sha: &str,
    ans: &Value,
) -> Result<Value> {
    let now = iso(read_now()?);
    Ok(json!({
        "schema": 2,
        "id": gid,
        "title": title,
        "spec": format!("{title} line branch {branch} from {from_branch} at {cut_sha}"),
        "graph": "release",
        "state": "open",
        "priority": 0,
        "release": release,
        "depends_on": [],
        "skip": {},
        "links": {},
        "flow": {"line": line_kind, "branch": branch, "from": from_branch, "cut": cut_sha},
        "records": {
            "approve_start": {
                "status": "done",
                "ok": true,
                "attempt": 1,
                "output": {
                    "decision": ans.get("decision").cloned().unwrap_or_else(|| json!("approved")),
                    "quote": ans.get("quote").cloned().unwrap_or_else(|| json!("approved")),
                    "decided_by": ans.get("decided_by").cloned().unwrap_or_else(|| json!("owner")),
                    "summary": format!("approved {branch}"),
                },
                "findings": [],
                "finished_at": now,
            }
        },
        "created_at": now,
    }))
}
