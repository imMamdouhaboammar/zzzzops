//! Thin `gh` CLI wrapper supporting `ZZZOPS_GH_BIN` and `ZZZOPS_TRACE` telemetry.

use crate::error::{ErrorCode, Refused, Result};
use crate::git::runner::trace_network;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

pub fn gh_bin() -> String {
    std::env::var("ZZZOPS_GH_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "gh".to_string())
}

pub fn run_gh(dir: &Path, args: &[&str]) -> Result<String> {
    let bin = gh_bin();
    let start = Instant::now();
    let mut cmd = Command::new(&bin);
    cmd.current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Ok(token_file) = std::env::var("ZZZOPS_GH_TOKEN_FILE") {
        if let Ok(fresh) = std::fs::read_to_string(token_file.trim()) {
            let trimmed = fresh.trim();
            if !trimmed.is_empty() {
                cmd.env("GH_TOKEN", trimmed);
            }
        }
    }
    let output = cmd
        .output()
        .map_err(|e| Refused::new(ErrorCode::Environment, format!("failed running {bin}: {e}")))?;
    let rc = output.status.code().unwrap_or(-1);
    trace_network(&bin, args, rc, start.elapsed().as_millis() as u64);
    if rc != 0 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Refused::new(
            ErrorCode::Remote,
            format!("gh {} failed (rc={rc}): {}", args.join(" "), stderr.trim()),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn run_gh_json(dir: &Path, args: &[&str]) -> Result<Value> {
    let out = run_gh(dir, args)?;
    serde_json::from_str(&out).map_err(|e| {
        Refused::new(
            ErrorCode::Remote,
            format!("invalid JSON from gh {}: {e}", args.join(" ")),
        )
    })
}

/// Creates a GitHub pull request via `gh pr create` (which prints the PR URL on stdout, not `--json`)
/// and returns `(number, url)`. Also accepts JSON `{number, url}` for fake `gh` test doubles.
pub fn create_pr(
    dir: &Path,
    head: &str,
    base: &str,
    title: &str,
    body: &str,
) -> Result<(u64, String)> {
    let out = run_gh(
        dir,
        &[
            "pr", "create", "--head", head, "--base", base, "--title", title, "--body", body,
        ],
    )?;
    if let Some(parsed) = parse_pr_create_output(&out) {
        return Ok(parsed);
    }
    let viewed = run_gh_json(dir, &["pr", "view", head, "--json", "number,url"])?;
    let num = viewed["number"].as_u64().ok_or_else(|| {
        Refused::new(
            ErrorCode::Remote,
            format!("gh pr view {head} missing numeric PR number"),
        )
    })?;
    let url = viewed["url"].as_str().unwrap_or("").to_string();
    Ok((num, url))
}

fn parse_pr_create_output(raw: &str) -> Option<(u64, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        if let Some(num) = val.get("number").and_then(Value::as_u64) {
            let url = val
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return Some((num, url));
        }
    }
    for line in trimmed.lines().rev() {
        let line = line.trim();
        if let Some(idx) = line.rfind("/pull/") {
            let tail = &line[idx + "/pull/".len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(num) = digits.parse::<u64>() {
                return Some((num, line.to_string()));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pr_create_output_handles_url_and_json() {
        assert_eq!(
            parse_pr_create_output("https://github.com/acme/repo/pull/156\n"),
            Some((156, "https://github.com/acme/repo/pull/156".to_string()))
        );
        assert_eq!(
            parse_pr_create_output(r#"{"number":42,"url":"https://github.com/acme/repo/pull/42"}"#),
            Some((42, "https://github.com/acme/repo/pull/42".to_string()))
        );
        assert_eq!(parse_pr_create_output("unexpected output"), None);
    }
}
