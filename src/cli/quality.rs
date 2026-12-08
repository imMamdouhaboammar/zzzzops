//! QualityLayer CLI verbs: `quality scan|receipts|done-means`, `done-means`, and `attest`.

use crate::cli::{discover_git, load_repo_and_graphs, parse_goal_id, GlobalOpts};
use crate::error::{ErrorCode, Refused, Result};
use crate::git::worktree::{changed_code_paths, code_tree_without_reviews, worktree_path};
use crate::quality::done_means::{
    load_attestations, parse_done_means, record_attestation, DoneVerdict,
};
use crate::quality::receipts::{load_receipts, verify_receipt_standing};
use crate::quality::scanners::run_quality_scan;
use crate::quality::QualityConfig;
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, Args)]
pub struct QualityArgs {
    #[command(subcommand)]
    pub cmd: QualityCmd,
}

#[derive(Debug, Clone, Subcommand)]
pub enum QualityCmd {
    /// Run QualityLayer changed-file scanners (secrets, dependencies, workflows, code, health).
    Scan(QualityScanArgs),
    /// Inspect CheckReceipts and verify standing against current code_tree.
    Receipts(GoalOnlyArgs),
    /// Parse Done-means contract points from design.doc and merge verdicts/attestations.
    DoneMeans(GoalOnlyArgs),
}

#[derive(Debug, Clone, Args)]
pub struct QualityScanArgs {
    #[arg(long, help = "Goal ID to scope scan to its worktree and base commit")]
    pub goal: Option<String>,
    #[arg(long, help = "Base git revision for changed-file discovery")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct GoalOnlyArgs {
    pub goal: String,
}

#[derive(Debug, Clone, Args)]
pub struct AttestArgs {
    pub goal: String,
    pub point: String,
    pub text: String,
    #[arg(long, default_value = "you", help = "Attestor: you or agent")]
    pub by: String,
    #[arg(long, help = "Optional repository-relative proof file path")]
    pub evidence: Option<String>,
}

pub fn run(g: &GlobalOpts, args: QualityArgs) -> Result<Value> {
    match args.cmd {
        QualityCmd::Scan(scan_args) => run_scan(g, scan_args),
        QualityCmd::Receipts(goal_args) => run_receipts(g, &goal_args.goal),
        QualityCmd::DoneMeans(goal_args) => run_done_means(g, &goal_args.goal),
    }
}

pub fn run_scan(g: &GlobalOpts, args: QualityScanArgs) -> Result<Value> {
    if let Some(raw_goal) = args.goal {
        let gid = parse_goal_id(&raw_goal)?;
        let (git, state, _) = load_repo_and_graphs(g, false)?;
        let doc = state
            .goals
            .get(&gid)
            .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?;

        let wt = worktree_path(&git, gid);
        let scan_root = if wt.exists() {
            wt.clone()
        } else {
            git.repo_root.clone()
        };
        let base_commit = args
            .base
            .as_deref()
            .or_else(|| doc["records"]["base"]["output"]["base_commit"].as_str())
            .unwrap_or(&state.integration_tip);
        let head_commit = git
            .run_in(&scan_root, &["rev-parse", "HEAD"], None, &[])
            .ok()
            .map(|o| o.stdout_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| state.integration_tip.clone());

        let code_tree = code_tree_without_reviews(&git, &head_commit)?;
        let mut files: BTreeSet<String> = changed_code_paths(&git, base_commit, &head_commit)?;
        collect_dirty_files(&git, &scan_root, &mut files);
        let file_list: Vec<String> = files.into_iter().collect();

        let cfg = QualityConfig::from_policy(&state.policy);
        let report = run_quality_scan(&scan_root, &code_tree, &file_list, &cfg)?;
        return Ok(json!({
            "ok": report.passed,
            "goal": gid,
            "report": report,
        }));
    }

    let git = discover_git(g)?;
    let cfg = load_repo_and_graphs(g, false)
        .map(|(_, state, _)| QualityConfig::from_policy(&state.policy))
        .unwrap_or_default();

    let mut files = BTreeSet::new();
    if let Some(base_rev) = args.base {
        files.extend(changed_code_paths(&git, &base_rev, "HEAD")?);
    }
    collect_dirty_files(&git, &git.repo_root, &mut files);
    if files.is_empty() {
        let tracked = git.run(&["ls-files"])?;
        if tracked.rc == 0 {
            for line in String::from_utf8_lossy(&tracked.stdout).lines().take(2000) {
                let t = line.trim();
                if !t.is_empty() {
                    files.insert(t.to_string());
                }
            }
        }
    }

    let head = git
        .rev_parse_opt("HEAD")?
        .unwrap_or_else(|| "working-tree".into());
    let file_list: Vec<String> = files.into_iter().collect();
    let report = run_quality_scan(&git.repo_root, &head, &file_list, &cfg)?;
    Ok(json!({
        "ok": report.passed,
        "report": report,
    }))
}

fn collect_dirty_files(git: &crate::git::runner::Git, dir: &Path, files: &mut BTreeSet<String>) {
    if let Ok(out) = git.run_in(dir, &["diff", "--name-only", "HEAD"], None, &[]) {
        if out.rc == 0 {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let t = line.trim();
                if !t.is_empty() {
                    files.insert(t.to_string());
                }
            }
        }
    }
    if let Ok(out) = git.run_in(
        dir,
        &["ls-files", "--others", "--exclude-standard"],
        None,
        &[],
    ) {
        if out.rc == 0 {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let t = line.trim();
                if !t.is_empty() {
                    files.insert(t.to_string());
                }
            }
        }
    }
}

pub fn run_receipts(g: &GlobalOpts, raw_goal: &str) -> Result<Value> {
    let gid = parse_goal_id(raw_goal)?;
    let (git, state, _) = load_repo_and_graphs(g, false)?;
    let doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?;

    let wt = worktree_path(&git, gid);
    let current_code_tree = if wt.exists() {
        let head = git
            .run_in(&wt, &["rev-parse", "HEAD"], None, &[])
            .ok()
            .map(|o| o.stdout_str())
            .filter(|s| !s.is_empty());
        if let Some(h) = head {
            code_tree_without_reviews(&git, &h)?
        } else {
            state.integration_tip.clone()
        }
    } else {
        doc["records"]["implement"]["output"]["code"]["tree"]
            .as_str()
            .unwrap_or(&state.integration_tip)
            .to_string()
    };

    let receipts = load_receipts(&git.repo_root, gid)?;
    let items: Vec<Value> = receipts
        .iter()
        .map(|r| {
            let standing = verify_receipt_standing(r, &current_code_tree);
            json!({
                "receipt": r,
                "standing": standing,
            })
        })
        .collect();

    Ok(json!({
        "ok": true,
        "goal": gid,
        "current_code_tree": current_code_tree,
        "receipts": items,
    }))
}

pub fn run_done_means(g: &GlobalOpts, raw_goal: &str) -> Result<Value> {
    let gid = parse_goal_id(raw_goal)?;
    let (git, state, _) = load_repo_and_graphs(g, false)?;
    let doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?;

    let markdown = read_design_markdown(&git, gid, doc)?;
    let points = parse_done_means(&markdown);
    let verdicts = extract_done_verdicts(doc);
    let attestations = load_attestations(&git.repo_root, gid)?;

    Ok(json!({
        "ok": true,
        "goal": gid,
        "points": points,
        "verdicts": verdicts,
        "attestations": attestations,
    }))
}

pub fn run_attest(g: &GlobalOpts, args: AttestArgs) -> Result<Value> {
    let gid = parse_goal_id(&args.goal)?;
    let (git, state, _) = load_repo_and_graphs(g, false)?;
    let doc = state
        .goals
        .get(&gid)
        .ok_or_else(|| Refused::new(ErrorCode::NotFound, format!("goal G{gid} not found")))?;

    let verdicts = extract_done_verdicts(doc);
    let att = record_attestation(
        &git.repo_root,
        gid,
        &verdicts,
        &args.point,
        &args.text,
        &args.by,
        args.evidence.as_deref(),
    )?;
    Ok(json!({
        "ok": true,
        "goal": gid,
        "attestation": att,
    }))
}

fn read_design_markdown(git: &crate::git::runner::Git, gid: u64, doc: &Value) -> Result<String> {
    let art = &doc["records"]["design"]["output"]["doc"];
    if let Some(blob) = art.get("blob").and_then(Value::as_str) {
        if let Some(bytes) = git.cat_blob(blob)? {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    if let Some(rel_path) = art.get("path").and_then(Value::as_str) {
        let wt_file = worktree_path(git, gid).join(rel_path);
        if wt_file.is_file() {
            if let Ok(text) = std::fs::read_to_string(wt_file) {
                return Ok(text);
            }
        }
        let repo_file = git.repo_root.join(rel_path);
        if repo_file.is_file() {
            if let Ok(text) = std::fs::read_to_string(repo_file) {
                return Ok(text);
            }
        }
    }
    Ok(doc["spec"].as_str().unwrap_or("").to_string())
}

fn extract_done_verdicts(doc: &Value) -> Vec<DoneVerdict> {
    for candidate in [
        doc.get("records")
            .and_then(|r| r.get("review_impl"))
            .and_then(|n| n.get("output"))
            .and_then(|o| o.get("done_verdicts")),
        doc.get("records")
            .and_then(|r| r.get("filter_impl"))
            .and_then(|n| n.get("output"))
            .and_then(|o| o.get("done_verdicts")),
        doc.get("records")
            .and_then(|r| r.get("run_tests"))
            .and_then(|n| n.get("output"))
            .and_then(|o| o.get("done_verdicts")),
        doc.get("done_verdicts"),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(parsed) = serde_json::from_value::<Vec<DoneVerdict>>(candidate.clone()) {
            return parsed;
        }
    }
    Vec::new()
}
