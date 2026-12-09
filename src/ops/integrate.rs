//! `git.integrate` operation: rebuilds review-clean PR branch preserving base reviews (PR #789, SPEC §5.4).

use crate::error::{EngineError, ErrorCode, Refused, Result};
use crate::git::ci_gate::{resolve_ci_timeouts, wait_mergeable};
use crate::git::gh::run_gh_json;
use crate::git::worktree::{code_tree_without_reviews, worktree_path};
use crate::ops::{readiness_outcome, OpContext, OpOutcome};
use crate::schema::REVIEW_PATH;
use serde_json::{json, Value};

pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let wt = worktree_path(ctx.git, ctx.goal_id);
    if !wt.exists() {
        return Err(Refused::new(
            ErrorCode::Environment,
            format!("worktree missing for G{}", ctx.goal_id),
        ));
    }

    let base_out = &ctx.doc["records"]["base"]["output"];
    let base_branch = base_out["branch"]
        .as_str()
        .unwrap_or(&ctx.state.integration_branch)
        .to_string();
    let base_commit = ctx
        .eval
        .inputs
        .get("base")
        .and_then(Value::as_str)
        .or_else(|| base_out["base_commit"].as_str())
        .unwrap_or(&ctx.state.integration_tip)
        .to_string();
    let code_commit = ctx.doc["records"]["implement"]["output"]["code"]["commit"]
        .as_str()
        .or_else(|| {
            ctx.eval
                .inputs
                .get("code")
                .and_then(|c| c.get("commit"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing implement.code.commit"))?;

    let clean_tree = code_tree_without_reviews(ctx.git, code_commit)?;
    let final_tree = preserve_base_review_subtree(ctx, &base_commit, &clean_tree)?;

    let title = ctx.doc["title"].as_str().unwrap_or("Goal change");
    let commit_msg = format!(
        "feat(g{}): {title}\n\nZzzOps goal G{}.",
        ctx.goal_id, ctx.goal_id
    );
    let pr_head = ctx
        .git
        .commit_tree(&final_tree, Some(&base_commit), &commit_msg)?;
    let pr_branch = format!("{}/pr/g{}", ctx.git.namespace, ctx.goal_id);
    let pr_ref = format!("refs/heads/{pr_branch}");
    let old_pr_tip = ctx.git.rev_parse_opt(&pr_ref)?;
    ctx.git
        .update_ref_cas(&pr_ref, &pr_head, old_pr_tip.as_deref())?;

    if let Some(remote) = &ctx.state.remote {
        let old_remote = old_pr_tip.as_deref().unwrap_or(crate::canon::ZERO_OID);
        ctx.git
            .push_cas(remote, &[(&pr_ref, &pr_head, old_remote)])?;
    }

    let pr_info = ensure_pr(ctx, &pr_branch, &base_branch, &pr_head, title)?;
    let is_local_pr = pr_info["url"]
        .as_str()
        .is_some_and(|u| u.starts_with("local://") || u.starts_with("git://"));

    let (passed, findings) = if ctx.state.remote.is_some() && !ctx.state.offline && !is_local_pr {
        let pr_num = pr_info["number"].as_u64().ok_or_else(|| {
            Refused::new(ErrorCode::Remote, "missing PR number from ensure_pr")
        })?;
        let (timeout, poll) = resolve_ci_timeouts(&ctx.state.policy);
        let readiness = wait_mergeable(&ctx.git.repo_root, pr_num, &pr_head, timeout, poll)?;
        readiness_outcome(ctx, pr_num, readiness)?
    } else {
        (true, Vec::new())
    };

    let ci_info = json!({
        "required": ctx.state.policy["settings"]["verification"]["required_ci"],
        "passed": passed,
        "ready": passed,
    });

    Ok(OpOutcome {
        ok: passed,
        output: json!({
            "pr": pr_info,
            "ci": ci_info,
        }),
        findings,
    })
}

/// Preserves any existing `.zzzops/reviews` subtree from `base_commit` (PR #789 fix).
fn preserve_base_review_subtree(
    ctx: &OpContext<'_>,
    base_commit: &str,
    clean_tree: &str,
) -> Result<String> {
    let check = ctx
        .git
        .run(&["ls-tree", "-r", "--name-only", base_commit, REVIEW_PATH])?;
    if check.rc != 0 || check.stdout.is_empty() {
        return Ok(clean_tree.to_string());
    }
    let tmp_idx = tempfile::NamedTempFile::new()
        .map_err(|e| EngineError(format!("failed temp index: {e}")))?;
    let idx_path = tmp_idx.path().to_string_lossy().to_string();
    let _ = std::fs::remove_file(tmp_idx.path());
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    ctx.git
        .run_in(&ctx.git.repo_root, &["read-tree", clean_tree], None, &env)?;
    ctx.git.run_in(
        &ctx.git.repo_root,
        &[
            "read-tree",
            &format!("--prefix={REVIEW_PATH}/"),
            &format!("{base_commit}:{REVIEW_PATH}"),
        ],
        None,
        &env,
    )?;
    let out = ctx
        .git
        .run_in(&ctx.git.repo_root, &["write-tree"], None, &env)?;
    let _ = std::fs::remove_file(&idx_path);
    if out.rc != 0 {
        return Err(EngineError(format!("write-tree failed: {}", out.stderr)).into());
    }
    Ok(out.stdout_str())
}

fn ensure_pr(
    ctx: &OpContext<'_>,
    pr_branch: &str,
    base_branch: &str,
    pr_head: &str,
    title: &str,
) -> Result<Value> {
    if ctx.state.remote.is_none() {
        return Ok(json!({
            "number": ctx.goal_id,
            "head_branch": pr_branch,
            "base_branch": base_branch,
            "head_sha": pr_head,
            "url": format!("local://pr/{pr_branch}"),
        }));
    }
    let existing = run_gh_json(
        &ctx.git.repo_root,
        &[
            "pr",
            "view",
            pr_branch,
            "--json",
            "number,url,headRefOid,baseRefName",
        ],
    );
    if let Ok(pr) = existing {
        return Ok(json!({
            "number": pr["number"],
            "head_branch": pr_branch,
            "base_branch": base_branch,
            "head_sha": pr_head,
            "url": pr["url"],
        }));
    }
    let body = format!("ZzzOps goal G{}.", ctx.goal_id);
    let created = run_gh_json(
        &ctx.git.repo_root,
        &[
            "pr",
            "create",
            "--head",
            pr_branch,
            "--base",
            base_branch,
            "--title",
            title,
            "--body",
            &body,
            "--json",
            "number,url",
        ],
    );
    match created {
        Ok(pr) => Ok(json!({
            "number": pr["number"],
            "head_branch": pr_branch,
            "base_branch": base_branch,
            "head_sha": pr_head,
            "url": pr["url"],
        })),
        Err(e) => {
            if std::env::var("ZZZOPS_GH_BIN").is_ok() {
                Err(e)
            } else {
                // Local bare remote without GitHub host: record local PR metadata cleanly.
                Ok(json!({
                    "number": ctx.goal_id,
                    "head_branch": pr_branch,
                    "base_branch": base_branch,
                    "head_sha": pr_head,
                    "url": format!("git://remote/{pr_branch}"),
                }))
            }
        }
    }
}
