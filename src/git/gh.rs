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
    let output = Command::new(&bin)
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
