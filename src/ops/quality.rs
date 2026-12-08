//! `quality.scan` operation: runs standalone QualityLayer scans on changed goal files and saves a CheckReceipt.

use crate::error::{ErrorCode, Refused, Result};
use crate::git::worktree::{changed_code_paths, code_tree_without_reviews, worktree_path};
use crate::ops::{OpContext, OpOutcome};
use crate::quality::receipts::{save_receipt, CheckReceipt};
use crate::quality::scanners::run_quality_scan;
use crate::quality::QualityConfig;
use serde_json::{json, Value};

pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let wt = worktree_path(ctx.git, ctx.goal_id);
    if !wt.exists() {
        return Err(Refused::new(
            ErrorCode::Environment,
            format!("worktree missing for G{}: {}", ctx.goal_id, wt.display()),
        ));
    }

    let base_commit = ctx.doc["records"]["base"]["output"]["base_commit"]
        .as_str()
        .unwrap_or(&ctx.state.integration_tip);
    let head_commit = ctx
        .git
        .run_in(&wt, &["rev-parse", "HEAD"], None, &[])
        .ok()
        .map(|o| o.stdout_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| base_commit.to_string());

    let code_tree = code_tree_without_reviews(ctx.git, &head_commit)?;
    let changed: Vec<String> = changed_code_paths(ctx.git, base_commit, &head_commit)?
        .into_iter()
        .collect();
    let cfg = QualityConfig::from_policy(&ctx.state.policy);
    let report = run_quality_scan(&wt, &code_tree, &changed, &cfg)?;

    let mut all_findings = Vec::new();
    let mut op_findings = Vec::new();
    for scan in &report.scans {
        for f in &scan.findings {
            all_findings.push(f.clone());
            if f.blocking && cfg.fail_on_blocking {
                op_findings.push(json!({
                    "id": format!("{}:{}:{}", ctx.node, ctx.attempt, f.id),
                    "target": "implement",
                    "target_fp": Value::Null,
                    "target_attempt": Value::Null,
                    "text": format!("[QualityLayer:{}] {}:{} - {}", f.rule, f.path, f.line, f.message),
                    "status": "open",
                    "response": Value::Null,
                    "rounds": 1,
                    "upheld": false,
                    "note": Value::Null,
                }));
            }
        }
    }

    let receipt = save_receipt(
        &ctx.git.repo_root,
        ctx.goal_id,
        CheckReceipt {
            goal_id: ctx.goal_id,
            node: ctx.node.to_string(),
            attempt: ctx.attempt,
            code_tree: code_tree.clone(),
            commands: Vec::new(),
            commands_passed: true,
            quality_passed: report.passed,
            all_checked: report.all_checked,
            findings: all_findings,
            elapsed_ms: report.elapsed_ms,
            timestamp: 0,
            receipt_sha256: String::new(),
        },
    )?;

    Ok(OpOutcome {
        ok: report.passed,
        output: json!({
            "report": report,
            "receipt_sha256": receipt.receipt_sha256,
        }),
        findings: op_findings,
    })
}
