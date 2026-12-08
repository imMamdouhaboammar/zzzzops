//! `zzzzops doctor`: comprehensive diagnostics for Git, policy, worktrees, leases, scanners, memory, and stability.

use crate::canon::read_now;
use crate::cli::{eval_portfolio, load_repo_and_graphs, GlobalOpts};
use crate::engine::stability::{check_mass_expiry, load_stability_state};
use crate::error::Result;
use crate::memory::store::list_memories;
use crate::quality::scanners::{discover_external_tool, ScanKind};
use clap::Args;
use serde_json::{json, Value};
use std::process::Command;

#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {}

pub fn run(g: &GlobalOpts, _args: DoctorArgs) -> Result<Value> {
    let git_version = Command::new("git")
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unavailable".into());

    let (git, state, graphs) = load_repo_and_graphs(g, false)?;
    let now = read_now()?;
    let portfolio = eval_portfolio(&state, &graphs, None)?;

    // Worktree hygiene check.
    let wt_dir = git.repo_root.join(".zzzops").join("worktrees");
    let mut worktrees = Vec::new();
    let mut orphan_worktrees = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&wt_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(id_str) = name.strip_prefix('g') {
                if let Ok(gid) = id_str.parse::<u64>() {
                    let closed_or_missing = state
                        .goals
                        .get(&gid)
                        .is_none_or(|d| d["state"].as_str() == Some("closed"));
                    worktrees.push(
                        json!({"goal": gid, "path": entry.path(), "stale": closed_or_missing}),
                    );
                    if closed_or_missing {
                        orphan_worktrees.push(name);
                    }
                }
            }
        }
    }

    // Lease health summary.
    let mut active_leases = 0usize;
    let mut expired_leases = 0usize;
    let mut abandoned_leases = 0usize;
    for lease in state.leases.values() {
        if lease.abandoned {
            abandoned_leases += 1;
        } else if lease.is_expired(now) {
            expired_leases += 1;
        } else {
            active_leases += 1;
        }
    }
    let mass_expiry = check_mass_expiry(&state.policy, &state, now);

    // Scanner availability matrix.
    let mut scanners = serde_json::Map::new();
    for kind in ScanKind::ALL {
        let bin = kind.default_external_bin();
        let discovered = discover_external_tool(bin);
        let has_builtin = matches!(
            kind,
            ScanKind::Secrets | ScanKind::Health | ScanKind::Workflows
        );
        scanners.insert(
            kind.as_str().to_string(),
            json!({
                "external_bin": bin,
                "external_available": discovered.is_some(),
                "external_path": discovered.map(|p| p.display().to_string()),
                "builtin_available": has_builtin,
            }),
        );
    }

    let memory_count = list_memories(&git.repo_root, None, 10_000)
        .map(|m| m.len())
        .unwrap_or(0);
    let stability = load_stability_state(&git.repo_root).unwrap_or_default();

    let hb_path = git
        .repo_root
        .join(".zzzops")
        .join("runtime")
        .join("factory-heartbeat.json");
    let heartbeat: Value = std::fs::read(&hb_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);

    let healthy = state.invalid_goals.is_empty() && mass_expiry.is_none();

    Ok(json!({
        "ok": true,
        "healthy": healthy,
        "git_version": git_version,
        "repo_root": git.repo_root,
        "integration_branch": state.integration_branch,
        "goals_total": state.goals.len(),
        "invalid_goals": state.invalid_goals,
        "portfolio": {
            "eligible_actions": portfolio.actions.len(),
            "needs_human": portfolio.needs_human.len(),
            "waiting": portfolio.waiting.len(),
            "running": portfolio.running.len(),
        },
        "worktrees": {
            "count": worktrees.len(),
            "orphan_or_closed": orphan_worktrees,
        },
        "leases": {
            "active": active_leases,
            "expired": expired_leases,
            "abandoned": abandoned_leases,
            "orphan": portfolio.orphan_leases.len(),
            "mass_expiry": mass_expiry,
        },
        "scanners": scanners,
        "memory": {
            "entries": memory_count,
        },
        "stability": {
            "circuit_breakers": stability.failures,
        },
        "factory_heartbeat": heartbeat,
    }))
}
