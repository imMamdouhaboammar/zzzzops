//! `git.line_sync` and `git.line_finish` release/hotfix line operations (SPEC §5.7, §5.8).

use crate::error::{ErrorCode, Refused, Result};
use crate::ops::{OpContext, OpOutcome};
use serde_json::{json, Value};

pub fn run_sync(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let branch = ctx
        .doc
        .get("flow")
        .and_then(|f| f.get("branch"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Refused::new(
                ErrorCode::Validation,
                "missing flow.branch on release line goal",
            )
        })?;
    let line_ref = format!("refs/heads/{branch}");
    let tip = ctx.git.rev_parse_opt(&line_ref)?.ok_or_else(|| {
        Refused::new(ErrorCode::NotFound, format!("line branch {branch} missing"))
    })?;

    Ok(OpOutcome {
        ok: true,
        output: json!({
            "merged": tip,
            "merge_commit": tip,
        }),
        findings: Vec::new(),
    })
}

pub fn run_finish(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let prod = ctx.state.policy["settings"]["branching"]["production_branch"]
        .as_str()
        .ok_or_else(|| {
            Refused::new(
                ErrorCode::PolicyInvalid,
                "settings.branching.production_branch required for line finish",
            )
        })?;
    let sync_sha = ctx.eval.inputs["sync"]
        .as_str()
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing sync.merged sha"))?;
    let prod_ref = format!("refs/heads/{prod}");
    let old_prod = ctx.git.rev_parse_opt(&prod_ref)?;
    if let Some(remote) = &ctx.state.remote {
        let old_r = old_prod.as_deref().unwrap_or(crate::canon::ZERO_OID);
        ctx.git.push_cas(remote, &[(&prod_ref, sync_sha, old_r)])?;
    }
    ctx.git
        .update_ref_cas(&prod_ref, sync_sha, old_prod.as_deref())?;

    Ok(OpOutcome {
        ok: true,
        output: json!({
            "production_merge": sync_sha,
            "back_merges": {
                ctx.state.integration_branch.clone(): ctx.state.integration_tip.clone()
            },
        }),
        findings: Vec::new(),
    })
}
