//! `github.pr_publish` operation: publishes repaired PR branch (or fork companion PR) and gates on CI mergeability.

use crate::canon::ZERO_OID;
use crate::error::{ErrorCode, Refused, Result};
use crate::git::ci_gate::{resolve_ci_timeouts, wait_mergeable};
use crate::git::gh::{run_gh, run_gh_json};
use crate::ops::{implement_code_commit, readiness_outcome, OpContext, OpOutcome};
use serde_json::{json, Value};

pub fn run(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    if ctx.state.offline {
        return Err(Refused::new(
            ErrorCode::Remote,
            "cannot publish PR in offline mode",
        ));
    }
    let remote = ctx.state.remote.as_deref().ok_or_else(|| {
        Refused::new(
            ErrorCode::Remote,
            "no remote configured for github.pr_publish",
        )
    })?;

    let pr = ctx
        .doc
        .get("links")
        .and_then(|l| l.get("pr"))
        .or_else(|| ctx.eval.inputs.get("pr"))
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing goal.links.pr"))?;

    let pr_number = pr
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing goal.links.pr.number"))?;
    let orig_head_sha = pr
        .get("head_sha")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing goal.links.pr.head_sha"))?;
    let head_ref = pr.get("head_ref").and_then(Value::as_str).unwrap_or("");
    let base_ref = pr
        .get("base_ref")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&ctx.state.integration_branch);
    let is_fork = pr.get("is_fork").and_then(Value::as_bool).unwrap_or(false);
    let orig_url = pr
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("https://github.com/pull/{pr_number}"));

    let prev_pub = &ctx.doc["records"]["publish"]["output"];
    let prev_companion = prev_pub["companion"].as_bool() == Some(true);
    let expected_remote_sha = prev_pub["pr"]["head_sha"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(orig_head_sha);

    let new_head = implement_code_commit(ctx).unwrap_or(expected_remote_sha);

    let has_code_change = new_head != expected_remote_sha;

    let (pub_number, pub_head_branch, pub_head_sha, pub_url, companion) = if !has_code_change {
        if prev_companion {
            let prev_pr = &prev_pub["pr"];
            let comp_num = prev_pr["number"].as_u64().unwrap_or(pr_number);
            let comp_branch = prev_pr["head_branch"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(head_ref)
                .to_string();
            let comp_sha = prev_pr["head_sha"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(expected_remote_sha)
                .to_string();
            let comp_url = prev_pr["url"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&orig_url)
                .to_string();
            (comp_num, comp_branch, comp_sha, comp_url, true)
        } else {
            (
                pr_number,
                head_ref.to_string(),
                expected_remote_sha.to_string(),
                orig_url,
                false,
            )
        }
    } else if is_fork {
        publish_fork_companion(ctx, remote, pr_number, base_ref, new_head)?
    } else {
        if head_ref.is_empty() {
            return Err(Refused::new(
                ErrorCode::NotReady,
                "missing goal.links.pr.head_ref",
            ));
        }
        let target_ref = format!("refs/heads/{head_ref}");
        ctx.git
            .push_cas(remote, &[(&target_ref, new_head, expected_remote_sha)])?;
        (
            pr_number,
            head_ref.to_string(),
            new_head.to_string(),
            orig_url,
            false,
        )
    };

    let (timeout, poll) = resolve_ci_timeouts(&ctx.state.policy);
    let readiness = wait_mergeable(&ctx.git.repo_root, pub_number, &pub_head_sha, timeout, poll)?;
    let (ready, findings) = readiness_outcome(ctx, pub_number, readiness)?;

    Ok(OpOutcome {
        ok: ready,
        output: json!({
            "pr": {
                "number": pub_number,
                "head_branch": pub_head_branch,
                "head_sha": pub_head_sha,
                "url": pub_url,
            },
            "companion": companion,
            "ci": {
                "ready": ready,
            },
        }),
        findings,
    })
}

fn publish_fork_companion(
    ctx: &OpContext<'_>,
    remote: &str,
    orig_pr_number: u64,
    base_ref: &str,
    new_head: &str,
) -> Result<(u64, String, String, String, bool)> {
    let companion_branch = format!("{}/pr/fork-{orig_pr_number}", ctx.git.namespace);
    let companion_ref = format!("refs/heads/{companion_branch}");

    let old_local = ctx.git.rev_parse_opt(&companion_ref)?;
    ctx.git
        .update_ref_cas(&companion_ref, new_head, old_local.as_deref())?;

    let remote_refs = ctx.git.ls_remote(remote, &companion_ref)?;
    let old_remote = remote_refs
        .get(&companion_ref)
        .map(String::as_str)
        .unwrap_or(ZERO_OID);
    ctx.git
        .push_cas(remote, &[(&companion_ref, new_head, old_remote)])?;

    let existing = run_gh_json(
        &ctx.git.repo_root,
        &["pr", "view", &companion_branch, "--json", "number,url"],
    );

    let (comp_num, comp_url) = if let Ok(pr) = existing {
        let num = pr["number"].as_u64().ok_or_else(|| {
            Refused::new(
                ErrorCode::Remote,
                "companion PR missing number in gh output",
            )
        })?;
        let url = pr["url"].as_str().unwrap_or("").to_string();
        (num, url)
    } else {
        let goal_title = ctx.doc["title"].as_str().unwrap_or("ZzzOps repair");
        let title = format!("Repair PR #{orig_pr_number}: {goal_title}");
        let body = format!(
            "Companion repair PR for #{orig_pr_number} (ZzzOps goal G{}).",
            ctx.goal_id
        );
        let created = run_gh_json(
            &ctx.git.repo_root,
            &[
                "pr",
                "create",
                "--base",
                base_ref,
                "--head",
                &companion_branch,
                "--title",
                &title,
                "--body",
                &body,
                "--json",
                "number,url",
            ],
        )?;
        let num = created["number"].as_u64().ok_or_else(|| {
            Refused::new(
                ErrorCode::Remote,
                "created companion PR missing number in gh output",
            )
        })?;
        let url = created["url"].as_str().unwrap_or("").to_string();

        let orig_pr_str = orig_pr_number.to_string();
        let comment_body = format!(
            "ZzzOps opened companion repair PR #{num} ({url}) from `{companion_branch}` at `{new_head}`."
        );
        run_gh(
            &ctx.git.repo_root,
            &["pr", "comment", &orig_pr_str, "--body", &comment_body],
        )?;

        (num, url)
    };

    Ok((
        comp_num,
        companion_branch,
        new_head.to_string(),
        comp_url,
        true,
    ))
}
