//! GitHub PR mergeability & CI status gate (`gh pr view --json ...`).

use crate::error::Result;
use crate::git::gh::run_gh_json;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

pub const DEFAULT_CI_TIMEOUT_MS: u64 = 1_800_000;
pub const DEFAULT_CI_POLL_MS: u64 = 15_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeReadiness {
    Ready,
    ChecksFailed(Vec<String>),
    Conflicting,
    HeadMoved { now: String },
    TimedOut,
}

/// Resolves `(timeout, poll)` from env overrides or `policy.settings.verification`.
pub fn resolve_ci_timeouts(policy: &Value) -> (Duration, Duration) {
    let timeout_ms = env_u64("ZZZOPS_CI_TIMEOUT_MS")
        .or_else(|| policy["settings"]["verification"]["ci_timeout_ms"].as_u64())
        .unwrap_or(DEFAULT_CI_TIMEOUT_MS);
    let poll_ms = env_u64("ZZZOPS_CI_POLL_MS")
        .or_else(|| policy["settings"]["verification"]["ci_poll_ms"].as_u64())
        .unwrap_or(DEFAULT_CI_POLL_MS);
    (
        Duration::from_millis(timeout_ms),
        Duration::from_millis(poll_ms.max(1)),
    )
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
}

/// Polls `gh pr view <pr>` until the PR at `expected_head` is mergeable, fails, moves, or times out.
pub fn wait_mergeable(
    repo_root: &Path,
    pr: u64,
    expected_head: &str,
    timeout: Duration,
    poll: Duration,
) -> Result<MergeReadiness> {
    let pr_str = pr.to_string();
    let deadline = Instant::now() + timeout;
    let mut attempt = 0u64;

    loop {
        attempt += 1;
        let val = run_gh_json(
            repo_root,
            &[
                "pr",
                "view",
                &pr_str,
                "--json",
                "mergeable,mergeStateStatus,headRefOid,statusCheckRollup",
            ],
        )?;

        if let Some(readiness) = evaluate_pr_status(&val, expected_head) {
            return Ok(readiness);
        }

        let now = Instant::now();
        if now >= deadline {
            eprintln!("ci_gate: PR #{pr} timed out waiting for mergeability");
            return Ok(MergeReadiness::TimedOut);
        }

        if attempt == 1 {
            eprintln!("ci_gate: waiting for PR #{pr} at {expected_head} to become mergeable...");
        }

        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Ok(MergeReadiness::TimedOut);
        }
        std::thread::sleep(poll.min(remaining));
    }
}

fn evaluate_pr_status(val: &Value, expected_head: &str) -> Option<MergeReadiness> {
    let now_head = val
        .get("headRefOid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    if now_head != expected_head {
        return Some(MergeReadiness::HeadMoved {
            now: now_head.to_string(),
        });
    }

    let mergeable = val
        .get("mergeable")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN");
    if mergeable == "CONFLICTING" {
        return Some(MergeReadiness::Conflicting);
    }

    let (failed, has_pending) = inspect_rollup(val.get("statusCheckRollup"));
    if !failed.is_empty() {
        return Some(MergeReadiness::ChecksFailed(failed));
    }

    if mergeable != "MERGEABLE" {
        return None;
    }

    let merge_state = val
        .get("mergeStateStatus")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN");

    match merge_state {
        "DIRTY" => Some(MergeReadiness::Conflicting),
        "CLEAN" | "HAS_HOOKS" | "UNSTABLE" if !has_pending => Some(MergeReadiness::Ready),
        _ => None,
    }
}

fn inspect_rollup(rollup: Option<&Value>) -> (Vec<String>, bool) {
    let Some(items) = rollup.and_then(Value::as_array) else {
        return (Vec::new(), false);
    };

    let mut failed = Vec::new();
    let mut has_pending = false;

    for item in items {
        let name = item
            .get("name")
            .or_else(|| item.get("context"))
            .and_then(Value::as_str)
            .unwrap_or("unknown-check")
            .to_string();

        let conclusion = item
            .get("conclusion")
            .or_else(|| item.get("state"))
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_uppercase());

        if let Some(ref c) = conclusion {
            if matches!(
                c.as_str(),
                "FAILURE"
                    | "TIMED_OUT"
                    | "CANCELLED"
                    | "ACTION_REQUIRED"
                    | "STARTUP_FAILURE"
                    | "ERROR"
            ) {
                failed.push(name);
                continue;
            }
            if matches!(c.as_str(), "PENDING" | "EXPECTED" | "") {
                has_pending = true;
                continue;
            }
        }

        let status = item
            .get("status")
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_uppercase());
        if let Some(ref s) = status {
            if s != "COMPLETED" {
                has_pending = true;
            }
        } else if conclusion.is_none() {
            has_pending = true;
        }
    }

    (failed, has_pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn evaluate_returns_none_when_head_ref_oid_missing_null_or_empty() {
        let expected = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        for val in [
            json!({"mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "statusCheckRollup": []}),
            json!({"mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "headRefOid": null, "statusCheckRollup": []}),
            json!({"mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "headRefOid": "", "statusCheckRollup": []}),
        ] {
            assert_eq!(evaluate_pr_status(&val, expected), None);
        }
    }

    #[test]
    fn inspect_rollup_treats_startup_failure_and_status_error_as_failed() {
        let head = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let val = json!({
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "UNSTABLE",
            "headRefOid": head,
            "statusCheckRollup": [
                {"name": "workflow-boot", "status": "COMPLETED", "conclusion": "STARTUP_FAILURE"},
                {"context": "legacy/ci", "state": "ERROR"}
            ]
        });
        assert_eq!(
            evaluate_pr_status(&val, head),
            Some(MergeReadiness::ChecksFailed(vec![
                "workflow-boot".to_string(),
                "legacy/ci".to_string(),
            ]))
        );
    }

    #[test]
    fn inspect_rollup_treats_status_expected_and_empty_as_pending() {
        let head = "cccccccccccccccccccccccccccccccccccccccc";
        for state in ["EXPECTED", "PENDING", ""] {
            let val = json!({
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "headRefOid": head,
                "statusCheckRollup": [
                    {"context": "legacy/ci", "state": state}
                ]
            });
            assert_eq!(evaluate_pr_status(&val, head), None);
        }
    }
}
