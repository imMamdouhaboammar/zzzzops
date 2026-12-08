//! `checks.run` operation: executes bounded verification commands + QualityLayer scans and saves CheckReceipts.

use crate::error::{ErrorCode, Refused, Result};
use crate::exec::{run_bounded_shell, BoundedExecOpts};
use crate::git::worktree::{changed_code_paths, code_tree_without_reviews, worktree_path};
use crate::ops::{OpContext, OpOutcome};
use crate::quality::receipts::{save_receipt, CheckReceipt};
use crate::quality::scanners::run_quality_scan;
use crate::quality::QualityConfig;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::Instant;

pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let wt = worktree_path(ctx.git, ctx.goal_id);
    if !wt.exists() {
        return Err(Refused::new(
            ErrorCode::Environment,
            format!("worktree missing for G{}: {}", ctx.goal_id, wt.display()),
        ));
    }

    let commands = collect_verification_commands(ctx);
    let timeout_ms = resolve_check_timeout_ms(ctx);
    let total_start = Instant::now();
    let mut results = Vec::new();
    let mut findings = Vec::new();
    let mut commands_ok = true;

    for (idx, cmd_str) in commands.iter().enumerate() {
        let opts = BoundedExecOpts {
            cwd: wt.clone(),
            timeout_ms,
            ..Default::default()
        };
        let out = run_bounded_shell(cmd_str, &opts)?;
        let passed = !out.timed_out && !out.output_exceeded && out.exit_code == Some(0);
        if !passed {
            commands_ok = false;
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let reason = if out.timed_out {
                format!("Verification command timed out after {timeout_ms}ms ({cmd_str})")
            } else if out.output_exceeded {
                format!("Verification command exceeded output cap ({cmd_str})")
            } else {
                let snippet = format!("{stdout}\n{stderr}");
                let clipped: String = snippet.chars().take(800).collect();
                format!("Verification command failed ({cmd_str}): {clipped}")
            };
            findings.push(json!({
                "id": format!("{}:{}:cmd_{idx}", ctx.node, ctx.attempt),
                "target": "implement",
                "target_fp": Value::Null,
                "target_attempt": Value::Null,
                "text": reason,
                "status": "open",
                "response": Value::Null,
                "rounds": 1,
                "upheld": false,
                "note": Value::Null,
            }));
        }
        results.push(json!({
            "command": cmd_str,
            "exit_code": out.exit_code.unwrap_or(-1),
            "passed": passed,
            "timed_out": out.timed_out,
            "output_exceeded": out.output_exceeded,
            "duration_ms": out.elapsed_ms,
        }));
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

    let qcfg = QualityConfig::from_policy(&ctx.state.policy);
    let mut quality_passed = true;
    let mut all_checked = true;
    let mut quality_findings = Vec::new();
    let mut quality_summary = json!(null);

    if qcfg.enabled && qcfg.run_in_checks {
        let changed: Vec<String> = changed_code_paths(ctx.git, base_commit, &head_commit)?
            .into_iter()
            .collect();
        let report = run_quality_scan(&wt, &code_tree, &changed, &qcfg)?;
        quality_passed = report.passed;
        all_checked = report.all_checked;
        for qf in report.scans.iter().flat_map(|s| s.findings.iter()) {
            quality_findings.push(qf.clone());
            if qf.blocking && qcfg.fail_on_blocking {
                findings.push(json!({
                    "id": format!("{}:{}:{}", ctx.node, ctx.attempt, qf.id),
                    "target": "implement",
                    "target_fp": Value::Null,
                    "target_attempt": Value::Null,
                    "text": format!("[QualityLayer:{}] {}:{} - {}", qf.rule, qf.path, qf.line, qf.message),
                    "status": "open",
                    "response": Value::Null,
                    "rounds": 1,
                    "upheld": false,
                    "note": Value::Null,
                }));
            }
        }
        quality_summary = serde_json::to_value(&report).unwrap_or(Value::Null);
    }

    let total_ms = total_start.elapsed().as_millis() as u64;
    let all_ok = commands_ok && quality_passed;

    let saved_receipt = save_receipt(
        &ctx.git.repo_root,
        ctx.goal_id,
        CheckReceipt {
            goal_id: ctx.goal_id,
            node: ctx.node.to_string(),
            attempt: ctx.attempt,
            code_tree: code_tree.clone(),
            commands: commands.clone(),
            commands_passed: commands_ok,
            quality_passed,
            all_checked,
            findings: quality_findings,
            elapsed_ms: total_ms,
            timestamp: 0,
            receipt_sha256: String::new(),
        },
    )?;

    Ok(OpOutcome {
        ok: all_ok,
        output: json!({
            "result": {
                "passed": all_ok,
                "commands_passed": commands_ok,
                "quality_passed": quality_passed,
                "code_tree": code_tree,
                "receipt_sha256": saved_receipt.receipt_sha256,
                "commands": results,
                "quality": quality_summary,
                "test_cost": {
                    "total_ms": total_ms,
                },
            }
        }),
        findings,
    })
}

fn collect_verification_commands(ctx: &OpContext<'_>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut cmds = Vec::new();

    if let Some(arr) = ctx.eval.inputs.get("commands").and_then(Value::as_array) {
        for cmd in arr.iter().filter_map(Value::as_str) {
            if seen.insert(cmd.to_string()) {
                cmds.push(cmd.to_string());
            }
        }
    }
    if let Some(arr) = ctx.state.policy["settings"]["verification"]["commands"].as_array() {
        for cmd in arr.iter().filter_map(Value::as_str) {
            if seen.insert(cmd.to_string()) {
                cmds.push(cmd.to_string());
            }
        }
    }
    cmds
}

fn resolve_check_timeout_ms(ctx: &OpContext<'_>) -> u64 {
    if let Ok(raw) = std::env::var("ZZZOPS_CHECK_TIMEOUT_MS") {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            if ms > 0 {
                return ms;
            }
        }
    }
    let mins = ctx.state.policy["settings"]["verification"]["timeout_minutes"]
        .as_u64()
        .unwrap_or(60);
    mins.saturating_mul(60_000)
}
