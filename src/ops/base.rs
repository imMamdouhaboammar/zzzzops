//! `git.base` operation: computes stack base, syncs worktree, and records replay metadata (SPEC §5.2).

use crate::error::{EngineError, ErrorCode, Refused, Result};
use crate::git::store::stack_ref;
use crate::git::worktree::{ensure_worktree, require_clean_worktree};
use crate::ops::{OpContext, OpOutcome};
use crate::schema::policy::required_caps;
use serde_json::{json, Value};

pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let deps: Vec<u64> = ctx
        .doc
        .get("depends_on")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();

    let (base_branch, base_commit, stack) = resolve_stack_base(ctx, &deps)?;
    let wt = ensure_worktree(ctx.git, ctx.goal_id, &base_commit)?;
    require_clean_worktree(ctx.git, &wt)?;

    let use_merge = required_caps(&ctx.state.policy["settings"])
        .map(|c| c.contains("merge_sync"))
        .unwrap_or(false);

    let is_anc = ctx.git.run_in(
        &wt,
        &["merge-base", "--is-ancestor", &base_commit, "HEAD"],
        None,
        &[],
    )?;
    if is_anc.rc != 0 {
        let sync_args: Vec<&str> = if use_merge {
            vec!["merge", "--no-edit", &base_commit]
        } else {
            vec!["rebase", &base_commit]
        };
        let sync_out = ctx.git.run_in(&wt, &sync_args, None, &[])?;
        if sync_out.rc != 0 {
            let abort = if use_merge {
                vec!["merge", "--abort"]
            } else {
                vec!["rebase", "--abort"]
            };
            let _ = ctx.git.run_in(&wt, &abort, None, &[]);
            return Err(Refused::new(
                ErrorCode::Conflict,
                format!(
                    "sync conflict against base {base_commit}: {}",
                    sync_out.stderr.trim()
                ),
            ));
        }
    }

    Ok(OpOutcome {
        ok: true,
        output: json!({
            "branch": base_branch,
            "base_commit": base_commit,
            "stack": stack,
            "replay_map": {},
            "replay_pos": {},
        }),
        findings: Vec::new(),
    })
}

fn resolve_stack_base(ctx: &OpContext<'_>, deps: &[u64]) -> Result<(String, String, Vec<u64>)> {
    let mut unmerged_prs: Vec<(u64, String, String)> = Vec::new();
    for &dep_id in deps {
        let Some(dep_doc) = ctx.state.goals.get(&dep_id) else {
            continue;
        };
        if dep_doc.get("state").and_then(Value::as_str) == Some("closed") {
            continue;
        }
        let merged = dep_doc
            .get("records")
            .and_then(|r| r.get("merge"))
            .and_then(|m| m.get("status"))
            .and_then(Value::as_str)
            == Some("done");
        if merged {
            continue;
        }
        if let Some(pr) = dep_doc
            .get("records")
            .and_then(|r| r.get("integrate"))
            .and_then(|i| i.get("output"))
            .and_then(|o| o.get("pr"))
        {
            if let (Some(branch), Some(head)) = (
                pr.get("head_branch").and_then(Value::as_str),
                pr.get("head_sha").and_then(Value::as_str),
            ) {
                unmerged_prs.push((dep_id, branch.to_string(), head.to_string()));
            }
        }
    }

    if unmerged_prs.is_empty() {
        return Ok((
            ctx.state.integration_branch.clone(),
            ctx.state.integration_tip.clone(),
            Vec::new(),
        ));
    }
    if unmerged_prs.len() == 1 {
        let (dep_id, branch, head) = unmerged_prs.remove(0);
        return Ok((branch, head, vec![dep_id]));
    }

    // Multiple unmerged dependencies: build an octopus/sequential combine commit on `<ns>/stack/g<id>`.
    let sref = stack_ref(&ctx.git.namespace, ctx.goal_id);
    let short_stack = sref.trim_start_matches("refs/heads/").to_string();
    let base_head = ctx.state.integration_tip.clone();
    let stack_ids: Vec<u64> = unmerged_prs.iter().map(|(id, _, _)| *id).collect();
    let mut tip = base_head;
    for (dep_id, _, head) in &unmerged_prs {
        let merge_tree = ctx.git.run(&["merge-tree", "--write-tree", &tip, head])?;
        if merge_tree.rc != 0 {
            return Err(Refused::new(
                ErrorCode::Conflict,
                format!("cannot stack dependencies: conflict merging G{dep_id}"),
            ));
        }
        let tree_oid = merge_tree
            .stdout_str()
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let msg = format!("zzzops stack G{} <- G{dep_id}", ctx.goal_id);
        let next_commit = ctx.git.commit_tree(&tree_oid, Some(&tip), &msg)?;
        tip = next_commit;
    }
    let old_tip = ctx.git.rev_parse_opt(&sref)?;
    if let Err(e) = ctx.git.update_ref_cas(&sref, &tip, old_tip.as_deref()) {
        return Err(EngineError(format!("failed updating stack ref: {e}")).into());
    }
    Ok((short_stack, tip, stack_ids))
}
