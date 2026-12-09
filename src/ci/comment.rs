//! Sticky PR/Issue comment rendering and `gh` upsert (`<!-- zzzzops:setup -->` / `<!-- zzzzops:status -->`).

use crate::error::Result;
use crate::git::gh::{run_gh, run_gh_json};
use serde_json::Value;
use std::fmt::Write as _;
use std::path::Path;

pub const SETUP_MARKER: &str = "<!-- zzzzops:setup -->";
pub const STATUS_MARKER: &str = "<!-- zzzzops:status -->";

pub fn render_setup_comment(repo_html_url: Option<&str>) -> String {
    let settings_link = repo_html_url
        .map(|u| format!("{}/settings/secrets/actions/new", u.trim_end_matches('/')))
        .unwrap_or_else(|| "Settings -> Secrets and variables -> Actions".to_string());
    format!(
        "{SETUP_MARKER}\n\
         ### zzzzops setup required: `NVIDIA_API_KEY` secret is missing\n\n\
         `zzzzops` could not run because the `NVIDIA_API_KEY` repository secret is not configured.\n\n\
         1. Add repository secret `NVIDIA_API_KEY` at: {settings_link}\n\
         2. Reopen this issue/PR or comment `/zzzzops retry` to start the run.\n"
    )
}

pub fn render_status_comment(
    goal_id: u64,
    doc: &Value,
    outcome: &str,
    reason: Option<&str>,
    failures: &[String],
) -> String {
    let mut out = String::new();
    let title = doc["title"].as_str().unwrap_or("Goal");
    let impl_summary = doc["records"]["implement"]["output"]["summary"]
        .as_str()
        .or_else(|| doc["records"]["design"]["output"]["summary"].as_str())
        .unwrap_or("");

    let _ = writeln!(out, "{STATUS_MARKER}");
    let _ = writeln!(out, "### zzzzops status — Goal G{goal_id}: {title}\n");
    if !impl_summary.is_empty() {
        let _ = writeln!(out, "**Summary:** {impl_summary}\n");
    }

    render_checks_section(&mut out, doc);
    render_quality_section(&mut out, doc);

    if !failures.is_empty() {
        let _ = writeln!(out, "#### Remaining Failures\n");
        for item in failures {
            let _ = writeln!(out, "- {item}");
        }
        let _ = writeln!(out);
    }

    match outcome {
        "ready_for_merge" => {
            let _ = writeln!(out, "**Ready — merge is yours.**");
        }
        "needs_human" => {
            let detail = reason.unwrap_or("Human input or repair intervention required.");
            let _ = writeln!(out, "**Needs human action:** {detail}");
        }
        _ => {
            let detail = reason.unwrap_or("Run failed.");
            let _ = writeln!(out, "**Failed:** {detail}");
        }
    }

    out
}

fn render_checks_section(out: &mut String, doc: &Value) {
    let checks_res = &doc["records"]["run_tests"]["output"]["result"];
    let _ = writeln!(out, "#### Checks\n");
    let cmds = checks_res.get("commands").and_then(Value::as_array);
    if let Some(arr) = cmds.filter(|a| !a.is_empty()) {
        let _ = writeln!(out, "| Command | Status | Exit | Duration |");
        let _ = writeln!(out, "| --- | --- | --- | --- |");
        for c in arr {
            let cmd = c["command"].as_str().unwrap_or("(command)");
            let passed = c["passed"].as_bool().unwrap_or(false);
            let status = if passed { "passed" } else { "failed" };
            let exit = c["exit_code"].as_i64().unwrap_or(-1);
            let ms = c["duration_ms"].as_u64().unwrap_or(0);
            let _ = writeln!(out, "| `{cmd}` | {status} | {exit} | {ms} ms |");
        }
        let _ = writeln!(out);
    } else {
        let _ = writeln!(out, "- Verification commands: none configured.\n");
    }

    let ci_ready = doc["records"]["integrate"]["output"]["ci"]["ready"]
        .as_bool()
        .or_else(|| doc["records"]["publish"]["output"]["ci"]["ready"].as_bool());
    if let Some(ready) = ci_ready {
        let label = if ready { "mergeable" } else { "not ready" };
        let _ = writeln!(out, "- GitHub PR mergeability gate: `{label}`\n");
    }
}

fn render_quality_section(out: &mut String, doc: &Value) {
    let quality = &doc["records"]["run_tests"]["output"]["result"]["quality"];
    let _ = writeln!(out, "#### QualityLayer\n");
    let Some(scans) = quality.get("scans").and_then(Value::as_array) else {
        let _ = writeln!(out, "- QualityLayer report unavailable (`not_checked`).\n");
        return;
    };

    let _ = writeln!(out, "| Scanner | Kind | State | Scanned | Findings |");
    let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
    let mut not_checked_notes: Vec<String> = Vec::new();

    for scan in scans {
        let name = scan["name"].as_str().unwrap_or("unknown");
        let kind = scan["kind"].as_str().unwrap_or("unknown");
        let raw_state = scan["state"].as_str().unwrap_or("not_checked");
        let scanned = scan["scanned"].as_u64().unwrap_or(0);
        let findings_cnt = scan
            .get("findings")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let nc_arr = scan.get("not_checked").and_then(Value::as_array);
        let has_nc = nc_arr.is_some_and(|a| !a.is_empty());

        // Never report a scanner with state=not_checked or non-empty not_checked entries as clean.
        let display_state = if raw_state == "not_checked" || (raw_state == "clean" && has_nc) {
            "not_checked"
        } else {
            raw_state
        };

        let _ = writeln!(
            out,
            "| {name} | {kind} | {display_state} | {scanned} | {findings_cnt} |"
        );

        if display_state == "not_checked" || has_nc {
            if let Some(items) = nc_arr.filter(|a| !a.is_empty()) {
                for item in items {
                    let reason = item["reason"].as_str().unwrap_or("not checked");
                    let path = item["path"].as_str();
                    if let Some(p) = path {
                        not_checked_notes.push(format!("`{name}` ({kind}, `{p}`): {reason}"));
                    } else {
                        not_checked_notes.push(format!("`{name}` ({kind}): {reason}"));
                    }
                }
            } else {
                not_checked_notes.push(format!("`{name}` ({kind}): not_checked"));
            }
        }
    }
    let _ = writeln!(out);

    if !not_checked_notes.is_empty() {
        let _ = writeln!(out, "**Not checked scanners (`not_checked`):**");
        for note in not_checked_notes {
            let _ = writeln!(out, "- {note}");
        }
        let _ = writeln!(out);
    }
}

/// Finds an existing sticky comment containing `marker` and edits it, or creates one.
pub fn upsert_sticky_comment(
    repo_root: &Path,
    repo_full_name: Option<&str>,
    number: u64,
    is_pr: bool,
    marker: &str,
    body: &str,
) -> Result<()> {
    let list_endpoint = match repo_full_name {
        Some(repo) if !repo.is_empty() => {
            format!("repos/{repo}/issues/{number}/comments?per_page=100")
        }
        _ => format!("repos/{{owner}}/{{repo}}/issues/{number}/comments?per_page=100"),
    };

    let existing_id = run_gh_json(repo_root, &["api", &list_endpoint])
        .ok()
        .and_then(|val| {
            val.as_array().and_then(|items| {
                items.iter().find_map(|c| {
                    let has_marker = c
                        .get("body")
                        .and_then(Value::as_str)
                        .is_some_and(|b| b.contains(marker));
                    if has_marker {
                        c.get("id").and_then(Value::as_u64)
                    } else {
                        None
                    }
                })
            })
        });

    if let Some(cid) = existing_id {
        let patch_endpoint = match repo_full_name {
            Some(repo) if !repo.is_empty() => format!("repos/{repo}/issues/comments/{cid}"),
            _ => format!("repos/{{owner}}/{{repo}}/issues/comments/{cid}"),
        };
        let body_arg = format!("body={body}");
        run_gh(
            repo_root,
            &["api", "--method", "PATCH", &patch_endpoint, "-f", &body_arg],
        )?;
    } else {
        let num_str = number.to_string();
        let verb = if is_pr { "pr" } else { "issue" };
        run_gh(repo_root, &[verb, "comment", &num_str, "--body", body])?;
    }

    Ok(())
}
