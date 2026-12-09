//! CI goal creation, superseded PR goal closing, spec truncation, and `refs/zzzops/*` syncing.

use crate::canon::{iso, read_now, ZERO_OID};
use crate::ci::event::{CiEvent, PrLink};
use crate::cli::decisions::{run_reopen, ReopenArgs};
use crate::cli::lifecycle::{run_new, NewArgs};
use crate::cli::{discover_git, load_repo_and_graphs, GlobalOpts};
use crate::error::{ErrorCode, Refused, Result};
use crate::git::gh::{run_gh, run_gh_json};
use crate::git::store::{
    delete_lease_cas, find_request_key, is_offline, resolve_remote, write_goal_cas,
};
use crate::schema::{SPEC_LIMIT, TEXT_LIMIT};
use serde_json::{json, Value};
use std::path::Path;

const TRUNC_MARKER: &str = "\n[truncated by zzzzops]";

pub fn ensure_goal_for_event(
    g: &GlobalOpts,
    event: &CiEvent,
    payload: &Value,
) -> Result<Option<u64>> {
    let (git, state, graphs) = load_repo_and_graphs(g, true)?;
    match event {
        CiEvent::IssueOpened {
            number,
            title,
            body,
            author,
        } => {
            let req_key = format!("gh-issue-{number}");
            if let Some(&gid) = find_request_key(&state.goals, &req_key).first() {
                return Ok(Some(gid));
            }
            let safe_title = sanitize_title(title, *number, "Issue");
            let raw_spec = if body.trim().is_empty() {
                format!("{safe_title}\n\nIssue #{number} by @{author}.")
            } else {
                format!("{safe_title}\n\n{body}")
            };
            let requested_graph = std::env::var("ZZZOPS_CI_GRAPH")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let graph_name = match requested_graph.as_deref() {
                Some(name) if graphs.contains_key(name) => name.to_string(),
                _ if graphs.contains_key("fast") => "fast".to_string(),
                _ => "default".to_string(),
            };
            let skip: Vec<&str> = graphs
                .get(&graph_name)
                .filter(|gr| gr.nodes.contains_key("approve_design"))
                .map(|_| vec!["approve_design"])
                .unwrap_or_default();
            let spec_val = json!({
                "title": safe_title,
                "spec": truncate_spec(&raw_spec),
                "graph": graph_name,
                "skip": skip,
                "request_key": req_key,
                "links": { "issue": number },
            });
            create_goal_via_new(g, &spec_val).map(Some)
        }
        CiEvent::PrReviewRequested {
            pr,
            review_id,
            review_body,
            reviewer,
        } => {
            let repo_full = payload["repository"]["full_name"].as_str().unwrap_or("");
            let feedback = collect_review_feedback(
                &git.repo_root,
                repo_full,
                pr.number,
                *review_id,
                review_body,
                reviewer,
                is_offline(g.offline),
            );
            let existing = state.goals.iter().rev().find(|(_, doc)| {
                doc["state"].as_str() == Some("open")
                    && (doc["links"]["pr"]["number"].as_u64() == Some(pr.number)
                        || doc["records"]["integrate"]["output"]["pr"]["number"].as_u64()
                            == Some(pr.number)
                        || doc["records"]["publish"]["output"]["pr"]["number"].as_u64()
                            == Some(pr.number))
            });
            if let Some((&gid, doc)) = existing {
                if doc
                    .get("records")
                    .and_then(|r| r.get("implement"))
                    .is_some()
                {
                    if let Err(e) = run_reopen(
                        g,
                        ReopenArgs {
                            goal: gid.to_string(),
                            node: "implement".into(),
                            note: feedback,
                        },
                    ) {
                        eprintln!("ci-run: reopen implement on G{gid} for PR review skipped: {e}");
                    }
                }
                return Ok(Some(gid));
            }
            let short_sha = &pr.head_sha[..pr.head_sha.len().min(12)];
            let req_key = format!("gh-pr-review-{}-{review_id}-{short_sha}", pr.number);
            if let Some(&gid) = find_request_key(&state.goals, &req_key).first() {
                return Ok(Some(gid));
            }
            let pr_title = payload["pull_request"]["title"].as_str().unwrap_or("");
            let safe_title = sanitize_title(pr_title, pr.number, "Address PR review");
            let raw_spec = format!("{safe_title}\n\n{feedback}");
            let spec_val = json!({
                "title": safe_title,
                "spec": truncate_spec(&raw_spec),
                "graph": "pr_repair",
                "request_key": req_key,
                "links": { "pr": pr },
            });
            create_goal_via_new(g, &spec_val).map(Some)
        }
        CiEvent::PrUpdated { pr, author } => {
            let short_sha = &pr.head_sha[..pr.head_sha.len().min(12)];
            let req_key = format!("gh-pr-{}-{short_sha}", pr.number);
            close_superseded_pr_goals(g, pr.number, &req_key)?;

            let (_git, fresh_state, _) = load_repo_and_graphs(g, true)?;
            if let Some(&gid) = find_request_key(&fresh_state.goals, &req_key).first() {
                return Ok(Some(gid));
            }
            let pr_title = payload["pull_request"]["title"]
                .as_str()
                .or_else(|| payload["issue"]["title"].as_str())
                .unwrap_or("");
            let pr_body = payload["pull_request"]["body"]
                .as_str()
                .or_else(|| payload["issue"]["body"].as_str())
                .unwrap_or("");
            let safe_title = sanitize_title(pr_title, pr.number, "Repair PR");
            let raw_spec = if pr_body.trim().is_empty() {
                format!(
                    "{safe_title}\n\nRepair PR #{} ({} -> {}) by @{author}.",
                    pr.number, pr.head_ref, pr.base_ref
                )
            } else {
                format!("{safe_title}\n\n{pr_body}")
            };
            let spec_val = json!({
                "title": safe_title,
                "spec": truncate_spec(&raw_spec),
                "graph": "pr_repair",
                "request_key": req_key,
                "links": { "pr": pr },
            });
            create_goal_via_new(g, &spec_val).map(Some)
        }
        CiEvent::Command {
            number,
            is_pr,
            text,
        } => {
            let existing = state.goals.iter().rev().find(|(_, doc)| {
                doc["state"].as_str() == Some("open")
                    && (doc["links"]["issue"].as_u64() == Some(*number)
                        || doc["links"]["pr"]["number"].as_u64() == Some(*number)
                        || doc["records"]["integrate"]["output"]["pr"]["number"].as_u64()
                            == Some(*number)
                        || doc["records"]["publish"]["output"]["pr"]["number"].as_u64()
                            == Some(*number))
            });
            if let Some((&gid, doc)) = existing {
                let cmd_word = text
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(cmd_word.as_str(), "retry" | "repair" | "run")
                    && doc
                        .get("records")
                        .and_then(|r| r.get("implement"))
                        .is_some()
                {
                    if let Err(e) = run_reopen(
                        g,
                        ReopenArgs {
                            goal: gid.to_string(),
                            node: "implement".into(),
                            note: format!("CI command: /zzzzops {text}"),
                        },
                    ) {
                        eprintln!("warning: run_reopen failed for G{gid}: {}", e.message);
                    }
                }
                return Ok(Some(gid));
            }
            let cmd_word = text
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if !is_pr {
                if let Some(issue) = payload.get("issue") {
                    let title = issue["title"].as_str().unwrap_or("");
                    let body = issue["body"].as_str().unwrap_or("");
                    let author = issue["user"]["login"].as_str().unwrap_or("user");
                    let synthetic = CiEvent::IssueOpened {
                        number: *number,
                        title: title.to_string(),
                        body: body.to_string(),
                        author: author.to_string(),
                    };
                    return ensure_goal_for_event(g, &synthetic, payload);
                }
            } else if matches!(cmd_word.as_str(), "retry" | "repair" | "run")
                && !state.offline
                && state.remote.is_some()
            {
                let num_str = number.to_string();
                match run_gh_json(
                    &git.repo_root,
                    &[
                        "pr",
                        "view",
                        &num_str,
                        "--json",
                        "number,headRefOid,headRefName,baseRefName,isCrossRepository,headRepositoryOwner",
                    ],
                ) {
                    Ok(pr_json) => {
                        let head_sha = pr_json["headRefOid"].as_str().unwrap_or("").to_string();
                        if !head_sha.is_empty() {
                            let head_ref =
                                pr_json["headRefName"].as_str().unwrap_or("").to_string();
                            let base_ref =
                                pr_json["baseRefName"].as_str().unwrap_or("").to_string();
                            let is_fork =
                                pr_json["isCrossRepository"].as_bool().unwrap_or(false);
                            let head_repo = pr_json["headRepositoryOwner"]["login"]
                                .as_str()
                                .or_else(|| pr_json["headRepositoryOwner"].as_str())
                                .unwrap_or("")
                                .to_string();
                            let url = pr_json["url"]
                                .as_str()
                                .or_else(|| payload["issue"]["pull_request"]["html_url"].as_str())
                                .map(String::from);
                            let author = payload["sender"]["login"]
                                .as_str()
                                .or_else(|| payload["issue"]["user"]["login"].as_str())
                                .unwrap_or("user")
                                .to_string();
                            let synthetic = CiEvent::PrUpdated {
                                pr: PrLink {
                                    number: pr_json["number"].as_u64().unwrap_or(*number),
                                    head_sha,
                                    head_repo,
                                    head_ref,
                                    base_ref,
                                    is_fork,
                                    url,
                                },
                                author,
                            };
                            return ensure_goal_for_event(g, &synthetic, payload);
                        }
                    }
                    Err(e) => {
                        eprintln!(
                            "warning: gh pr view #{number} failed for /zzzzops {cmd_word}: {}",
                            e.message
                        );
                    }
                }
            }
            Ok(None)
        }
        CiEvent::Ignore { .. } => Ok(None),
    }
}

pub fn close_superseded_pr_goals(g: &GlobalOpts, pr_number: u64, current_key: &str) -> Result<()> {
    let (git, state, _graphs) = load_repo_and_graphs(g, true)?;
    let now_str = iso(read_now()?);
    for (&gid, doc) in &state.goals {
        if doc["state"].as_str() != Some("open")
            || doc["links"]["pr"]["number"].as_u64() != Some(pr_number)
            || doc["request_key"].as_str() == Some(current_key)
        {
            continue;
        }
        let mut next_doc = doc.clone();
        next_doc["state"] = Value::String("closed".into());
        next_doc["closed"] = Value::String(now_str.clone());
        next_doc["closed_reason"] = Value::String("superseded".into());
        write_goal_cas(
            &git,
            state.remote.as_deref(),
            gid,
            Some(&state.goal_tips[&gid]),
            &next_doc,
            "close",
            &format!("superseded by {current_key}"),
        )?;
        for ((lgid, node), lease) in &state.leases {
            if *lgid == gid {
                let _ = delete_lease_cas(&git, state.remote.as_deref(), gid, node, &lease.tip);
            }
        }
        eprintln!("ci-run: closed superseded goal G{gid} for PR #{pr_number}");
    }
    Ok(())
}

pub fn create_goal_via_new(g: &GlobalOpts, spec_val: &Value) -> Result<u64> {
    let tmp = tempfile::NamedTempFile::new().map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("temp goal file failed: {e}"),
        )
    })?;
    std::fs::write(
        tmp.path(),
        serde_json::to_vec(spec_val).expect("JSON infallible"),
    )
    .map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("write goal file failed: {e}"),
        )
    })?;
    let out = run_new(
        g,
        NewArgs {
            file: tmp.path().to_path_buf(),
        },
    )?;
    out["goal"]
        .as_u64()
        .ok_or_else(|| Refused::new(ErrorCode::EngineBug, "new goal missing id"))
}

pub fn mark_pr_ready(repo_root: &Path, pr_number: u64) -> Result<()> {
    let pr_str = pr_number.to_string();
    if let Err(e) = run_gh(repo_root, &["pr", "ready", &pr_str]) {
        if !e.message.to_ascii_lowercase().contains("already") {
            return Err(e);
        }
    }
    Ok(())
}

pub fn extract_pr_info(doc: &Value) -> (Option<u64>, Option<String>) {
    for path in [
        &doc["records"]["integrate"]["output"]["pr"],
        &doc["records"]["publish"]["output"]["pr"],
        &doc["links"]["pr"],
    ] {
        let num = path.get("number").and_then(Value::as_u64);
        let url = path
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        if num.is_some() || url.is_some() {
            return (num, url);
        }
    }
    (None, None)
}

pub fn is_local_pr(url: Option<&str>) -> bool {
    url.is_some_and(|u| u.starts_with("local://") || u.starts_with("git://"))
}

pub fn sanitize_title(raw: &str, number: u64, prefix: &str) -> String {
    let single: String = raw
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let trimmed = single.trim();
    if trimmed.is_empty() {
        return format!("{prefix} #{number}");
    }
    let mut end = trimmed.len().min(TEXT_LIMIT);
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_string()
}

pub fn truncate_spec(raw: &str) -> String {
    if raw.len() <= SPEC_LIMIT {
        return raw.to_string();
    }
    let budget = SPEC_LIMIT.saturating_sub(TRUNC_MARKER.len());
    let mut end = budget.min(raw.len());
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNC_MARKER}", raw[..end].trim_end())
}

pub fn push_zzzops_refs(g: &GlobalOpts) {
    if is_offline(g.offline) {
        return;
    }
    let Ok(git) = discover_git(g) else { return };
    let Ok(Some(remote)) = resolve_remote(&git, g.remote.as_deref()) else {
        return;
    };
    let ns = &git.namespace;
    let prefixes = [
        format!("refs/heads/{ns}/goal/"),
        format!("refs/heads/{ns}/work/"),
        format!("refs/heads/{ns}/stack/"),
        format!("refs/heads/{ns}/lease/"),
        format!("refs/{ns}/"),
    ];
    let mut args = vec!["for-each-ref", "--format=%(objectname)\t%(refname)"];
    for p in &prefixes {
        args.push(p.as_str());
    }
    let Ok(out) = git.run(&args) else { return };
    if out.rc != 0 {
        return;
    }
    let local_refs: Vec<(String, String)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(o, r)| (r.trim().to_string(), o.trim().to_string()))
        .filter(|(r, o)| !r.is_empty() && !o.is_empty())
        .collect();
    if local_refs.is_empty() {
        return;
    }
    let mut remote_map = git
        .ls_remote(&remote, &format!("refs/heads/{ns}/*"))
        .unwrap_or_default();
    remote_map.extend(
        git.ls_remote(&remote, &format!("refs/{ns}/*"))
            .unwrap_or_default(),
    );

    let updates: Vec<(String, String, String)> = local_refs
        .into_iter()
        .filter_map(|(rname, oid)| {
            let old = remote_map
                .get(&rname)
                .map(String::as_str)
                .unwrap_or(ZERO_OID);
            (old != oid).then(|| (rname, oid, old.to_string()))
        })
        .collect();
    let refs_slice: Vec<(&str, &str, &str)> = updates
        .iter()
        .map(|(r, n, o)| (r.as_str(), n.as_str(), o.as_str()))
        .collect();
    if let Err(e) = git.push_cas(&remote, &refs_slice) {
        eprintln!("ci-run: warning: failed pushing zzzzops refs to {remote}: {e}");
    }
}

fn collect_review_feedback(
    repo_root: &Path,
    repo_full: &str,
    pr_number: u64,
    review_id: u64,
    review_body: &str,
    reviewer: &str,
    offline: bool,
) -> String {
    let mut parts = vec![format!(
        "PR #{pr_number} review changes requested by @{reviewer}:"
    )];
    if !review_body.trim().is_empty() {
        parts.push(review_body.trim().to_string());
    }
    if !offline && !repo_full.is_empty() && review_id > 0 {
        let endpoint = format!("repos/{repo_full}/pulls/{pr_number}/reviews/{review_id}/comments");
        if let Ok(Value::Array(comments)) = run_gh_json(repo_root, &["api", &endpoint]) {
            let mut lines = Vec::new();
            for c in comments.iter().take(25) {
                let path = c.get("path").and_then(Value::as_str).unwrap_or("unknown");
                let line = c
                    .get("line")
                    .or_else(|| c.get("original_line"))
                    .and_then(Value::as_u64)
                    .map(|n| format!(":{n}"))
                    .unwrap_or_default();
                let body = c.get("body").and_then(Value::as_str).unwrap_or("").trim();
                if !body.is_empty() {
                    lines.push(format!("- `{path}{line}`: {body}"));
                }
            }
            if !lines.is_empty() {
                parts.push(format!("Inline review comments:\n{}", lines.join("\n")));
            }
        }
    }
    truncate_spec(&parts.join("\n\n"))
}
