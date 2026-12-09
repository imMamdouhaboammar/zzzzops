//! `github.pr_base` operation: fetches PR head, checks out goal worktree, and merges base branch.

use crate::error::{EngineError, ErrorCode, Refused, Result};
use crate::git::worktree::{ensure_worktree, require_clean_worktree};
use crate::ops::{OpContext, OpOutcome};
use serde_json::{json, Value};

pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let pr = ctx
        .doc
        .get("links")
        .and_then(|l| l.get("pr"))
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing goal.links.pr"))?;

    let pr_number = pr
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing goal.links.pr.number"))?;
    let head_sha = pr
        .get("head_sha")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing goal.links.pr.head_sha"))?;
    let base_ref = pr
        .get("base_ref")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&ctx.state.integration_branch);

    if !ctx.state.offline {
        if let Some(remote) = ctx.state.remote.as_deref() {
            let refspec = format!("pull/{pr_number}/head");
            let fetch_out = ctx.git.run(&["fetch", remote, &refspec])?;
            if fetch_out.rc != 0 {
                return Err(Refused::new(
                    ErrorCode::Remote,
                    format!(
                        "failed fetching {refspec} from {remote}: {}",
                        fetch_out.stderr.trim()
                    ),
                ));
            }
        }
    }

    let head_check = ctx
        .git
        .run(&["cat-file", "-e", &format!("{head_sha}^{{commit}}")])?;
    if head_check.rc != 0 {
        return Err(Refused::new(
            ErrorCode::NotReady,
            format!("PR head commit {head_sha} not found locally"),
        ));
    }

    let base_commit = resolve_base_commit(ctx, base_ref)?;

    let wt = ensure_worktree(ctx.git, ctx.goal_id, head_sha)?;
    require_clean_worktree(ctx.git, &wt)?;

    let current_head = ctx
        .git
        .run_in(&wt, &["rev-parse", "HEAD"], None, &[])?
        .stdout_str();
    if current_head != head_sha {
        let reset_out = ctx
            .git
            .run_in(&wt, &["reset", "--hard", head_sha], None, &[])?;
        if reset_out.rc != 0 {
            return Err(EngineError(format!(
                "git reset --hard {head_sha} failed: {}",
                reset_out.stderr.trim()
            ))
            .into());
        }
        let clean_out = ctx.git.run_in(&wt, &["clean", "-fd"], None, &[])?;
        if clean_out.rc != 0 {
            return Err(EngineError(format!(
                "git clean -fd failed: {}",
                clean_out.stderr.trim()
            ))
            .into());
        }
    }

    let is_anc = ctx.git.run_in(
        &wt,
        &["merge-base", "--is-ancestor", &base_commit, "HEAD"],
        None,
        &[],
    )?;

    let mut merged_base = false;
    let mut conflicts: Vec<String> = Vec::new();
    let mut findings: Vec<Value> = Vec::new();

    if is_anc.rc != 0 {
        let merge_out = ctx
            .git
            .run_in(&wt, &["merge", "--no-edit", &base_commit], None, &[])?;
        if merge_out.rc == 0 {
            merged_base = true;
        } else {
            let diff_out =
                ctx.git
                    .run_in(&wt, &["diff", "--name-only", "--diff-filter=U"], None, &[])?;
            conflicts = String::from_utf8_lossy(&diff_out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let _ = ctx.git.run_in(&wt, &["merge", "--abort"], None, &[]);

            if conflicts.is_empty() {
                return Err(EngineError(format!(
                    "git merge {base_commit} failed without conflict paths: {}",
                    merge_out.stderr.trim()
                ))
                .into());
            }

            for (idx, path) in conflicts.iter().enumerate() {
                findings.push(json!({
                    "id": format!("{}:{}:conflict_{idx}", ctx.node, ctx.attempt),
                    "target": "implement",
                    "target_fp": Value::Null,
                    "target_attempt": Value::Null,
                    "text": format!("Merge conflict with {base_ref} ({base_commit}) in {path}"),
                    "status": "open",
                    "response": Value::Null,
                    "rounds": 1,
                    "upheld": false,
                    "note": Value::Null,
                }));
            }
        }
    }

    Ok(OpOutcome {
        ok: true,
        output: json!({
            "branch": base_ref,
            "base_commit": base_commit,
            "pr_head": head_sha,
            "merged_base": merged_base,
            "conflicts": conflicts,
        }),
        findings,
    })
}

fn resolve_base_commit(ctx: &OpContext<'_>, base_ref: &str) -> Result<String> {
    let local_ref = format!("refs/heads/{base_ref}");
    if let Some(oid) = ctx.git.rev_parse_opt(&local_ref)? {
        return Ok(oid);
    }
    if let Some(remote) = ctx.state.remote.as_deref() {
        let remote_ref = format!("refs/remotes/{remote}/{base_ref}");
        if let Some(oid) = ctx.git.rev_parse_opt(&remote_ref)? {
            return Ok(oid);
        }
    }
    if let Some(oid) = ctx.git.rev_parse_opt(base_ref)? {
        return Ok(oid);
    }
    if base_ref == ctx.state.integration_branch {
        return Ok(ctx.state.integration_tip.clone());
    }
    Err(Refused::new(
        ErrorCode::NotFound,
        format!("base ref {base_ref:?} not found"),
    ))
}
