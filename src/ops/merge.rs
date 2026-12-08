//! `github.merge` operation: merges reviewed PR at exact head commit (SPEC §5.5).

use crate::canon::{iso, read_now};
use crate::error::{EngineError, ErrorCode, Refused, Result};
use crate::git::gh::run_gh;
use crate::ops::{OpContext, OpOutcome};
use serde_json::{json, Value};

pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let pr = &ctx.eval.inputs["pr"];
    let head_sha = pr
        .get("head_sha")
        .and_then(Value::as_str)
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing pr.head_sha"))?;
    let base_branch = pr
        .get("base_branch")
        .and_then(Value::as_str)
        .unwrap_or(&ctx.state.integration_branch);
    let pr_number = pr
        .get("number")
        .and_then(Value::as_u64)
        .map(|n| n.to_string())
        .unwrap_or_else(|| ctx.goal_id.to_string());

    let method = ctx.state.policy["settings"]["merge"]["method"]
        .as_str()
        .unwrap_or("merge");
    let flag = match method {
        "squash" => "--squash",
        "rebase" => "--rebase",
        _ => "--merge",
    };

    let mut merge_commit = head_sha.to_string();
    if ctx.state.remote.is_some() && std::env::var("ZZZOPS_GH_BIN").is_ok() {
        run_gh(
            &ctx.git.repo_root,
            &[
                "pr",
                "merge",
                &pr_number,
                flag,
                "--match-head-commit",
                head_sha,
            ],
        )?;
    } else {
        // Local git merge on integration branch ref when no GitHub host is wired.
        let int_ref = format!("refs/heads/{base_branch}");
        let old_int = ctx.git.rev_parse_opt(&int_ref)?;
        let tree = ctx
            .git
            .ok(&["rev-parse", &format!("{head_sha}^{{tree}}")])?;
        let msg = format!("Merge PR #{pr_number} (G{})", ctx.goal_id);
        merge_commit = if let Some(parent) = old_int.as_deref() {
            let mut cmd = vec!["commit-tree", &tree, "-p", parent, "-p", head_sha];
            let now_str = crate::canon::git_date(read_now()?);
            let out = ctx.git.run_in(
                &ctx.git.repo_root,
                &cmd,
                Some(msg.as_bytes()),
                &[
                    ("GIT_AUTHOR_DATE", now_str.as_str()),
                    ("GIT_COMMITTER_DATE", now_str.as_str()),
                ],
            )?;
            let _ = &mut cmd;
            if out.rc != 0 {
                return Err(
                    EngineError(format!("local merge commit-tree failed: {}", out.stderr)).into(),
                );
            }
            out.stdout_str()
        } else {
            head_sha.to_string()
        };
        if let Some(remote) = &ctx.state.remote {
            let old_r = old_int.as_deref().unwrap_or(crate::canon::ZERO_OID);
            ctx.git
                .push_cas(remote, &[(&int_ref, &merge_commit, old_r)])?;
        }
        ctx.git
            .update_ref_cas(&int_ref, &merge_commit, old_int.as_deref())?;
    }

    let merged_at = iso(read_now()?);
    Ok(OpOutcome {
        ok: true,
        output: json!({
            "merge_commit": merge_commit,
            "merged_at": merged_at,
        }),
        findings: Vec::new(),
    })
}
