//! Stability invariants: reviewer independence, crash-loop circuit breakers, attempt budgets, and mass expiry.

use crate::canon::read_now;
use crate::error::{ErrorCode, Refused, Result};
use crate::fs_lock::FileLock;
use crate::git::atomic_write;
use crate::git::store::RepoState;
use crate::schema::workflow::Graph;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StabilityConfig {
    pub max_consecutive_failures: u64,
    pub max_attempts_per_node: u64,
    pub max_total_attempts_per_goal: u64,
    pub mass_expiry_threshold: usize,
    pub allow_self_review: bool,
    pub strict_provider_independence: bool,
}

impl Default for StabilityConfig {
    fn default() -> Self {
        Self {
            max_consecutive_failures: 3,
            max_attempts_per_node: 12,
            max_total_attempts_per_goal: 60,
            mass_expiry_threshold: 3,
            allow_self_review: false,
            strict_provider_independence: false,
        }
    }
}

impl StabilityConfig {
    pub fn from_policy(policy: &Value) -> Self {
        let mut cfg = Self::default();
        let Some(s) = policy
            .get("settings")
            .and_then(|v| v.get("stability"))
            .and_then(Value::as_object)
        else {
            return cfg;
        };
        if let Some(v) = s.get("max_consecutive_failures").and_then(Value::as_u64) {
            cfg.max_consecutive_failures = v.max(1);
        }
        if let Some(v) = s.get("max_attempts_per_node").and_then(Value::as_u64) {
            cfg.max_attempts_per_node = v.max(1);
        }
        if let Some(v) = s.get("max_total_attempts_per_goal").and_then(Value::as_u64) {
            cfg.max_total_attempts_per_goal = v.max(1);
        }
        if let Some(v) = s.get("mass_expiry_threshold").and_then(Value::as_u64) {
            cfg.mass_expiry_threshold = (v as usize).max(1);
        }
        if let Some(v) = s.get("allow_self_review").and_then(Value::as_bool) {
            cfg.allow_self_review = v;
        }
        if let Some(v) = s
            .get("strict_provider_independence")
            .and_then(Value::as_bool)
        {
            cfg.strict_provider_independence = v;
        }
        cfg
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FailureRecord {
    pub consecutive_failures: u64,
    pub last_reason: String,
    pub last_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StabilityState {
    pub failures: BTreeMap<String, FailureRecord>,
}

pub fn stability_state_path(repo_root: &Path) -> PathBuf {
    repo_root
        .join(".zzzops")
        .join("runtime")
        .join("stability.json")
}

fn failure_key(goal_id: u64, node: &str) -> String {
    format!("g{goal_id}:{node}")
}

/// Enforces reviewer independence against the author of the review's subject node.
pub fn enforce_independence(
    graph: &Graph,
    policy: &Value,
    doc: &Value,
    node: &str,
    holder: &str,
) -> Result<()> {
    let cfg = StabilityConfig::from_policy(policy);
    if cfg.allow_self_review {
        return Ok(());
    }
    let Some(subject) = graph.subject(node) else {
        return Ok(());
    };
    let Some(subject_holder) = doc
        .get("records")
        .and_then(|r| r.get(subject))
        .and_then(|r| r.get("holder"))
        .and_then(Value::as_str)
    else {
        return Ok(());
    };

    if subject_holder == holder {
        return Err(Refused::new(
            ErrorCode::Independence,
            format!(
                "holder {holder:?} authored subject {subject:?} and cannot review it in {node:?}"
            ),
        )
        .with_hint("Claim the review with a distinct worker holder identity."));
    }

    if cfg.strict_provider_independence {
        let subj_provider = subject_holder.split(':').next().unwrap_or("");
        let rev_provider = holder.split(':').next().unwrap_or("");
        if !subj_provider.is_empty() && subj_provider == rev_provider {
            return Err(Refused::new(
                ErrorCode::Independence,
                format!(
                    "strict_provider_independence forbids {holder:?} from reviewing {subject:?} authored by same provider {subj_provider:?}"
                ),
            ));
        }
    }

    Ok(())
}

/// Enforces per-node and per-goal attempt budgets before claiming a new attempt.
pub fn check_budget(policy: &Value, doc: &Value, node: &str, next_attempt: u64) -> Result<()> {
    let cfg = StabilityConfig::from_policy(policy);
    if next_attempt > cfg.max_attempts_per_node {
        return Err(Refused::new(
            ErrorCode::BudgetExceeded,
            format!(
                "node {node:?} attempt {next_attempt} exceeds max_attempts_per_node ({})",
                cfg.max_attempts_per_node
            ),
        )
        .with_hint(
            "Inspect repeated failures or raise settings.stability.max_attempts_per_node.",
        ));
    }

    let total_attempts: u64 = doc
        .get("records")
        .and_then(Value::as_object)
        .map(|records| {
            records
                .values()
                .filter_map(|r| r.get("attempt").and_then(Value::as_u64))
                .sum()
        })
        .unwrap_or(0);
    if total_attempts >= cfg.max_total_attempts_per_goal {
        return Err(Refused::new(
            ErrorCode::BudgetExceeded,
            format!(
                "goal total attempts ({total_attempts}) reached max_total_attempts_per_goal ({})",
                cfg.max_total_attempts_per_goal
            ),
        ));
    }
    Ok(())
}

/// Refuses starting a node whose consecutive failure count tripped the crash-loop circuit breaker.
pub fn check_crash_loop(repo_root: &Path, policy: &Value, goal_id: u64, node: &str) -> Result<()> {
    let cfg = StabilityConfig::from_policy(policy);
    let state = load_stability_state(repo_root)?;
    let key = failure_key(goal_id, node);
    if let Some(rec) = state.failures.get(&key) {
        if rec.consecutive_failures >= cfg.max_consecutive_failures {
            return Err(Refused::new(
                ErrorCode::CrashLoop,
                format!(
                    "circuit breaker tripped for G{goal_id} {node}: {} consecutive failures (last: {})",
                    rec.consecutive_failures, rec.last_reason
                ),
            )
            .with_details(json!({
                "goal": goal_id,
                "node": node,
                "consecutive_failures": rec.consecutive_failures,
                "threshold": cfg.max_consecutive_failures,
                "last_reason": rec.last_reason,
            }))
            .with_hint(format!(
                "Run `zzzzops reopen {goal_id} {node} --note \"investigated\"` or pass `--force` to reset."
            )));
        }
    }
    Ok(())
}

/// Increments the consecutive failure counter for `(goal_id, node)` atomically.
pub fn record_node_failure(
    repo_root: &Path,
    goal_id: u64,
    node: &str,
    reason: &str,
) -> Result<u64> {
    let path = stability_state_path(repo_root);
    let lock_path = path.with_extension("json.lock");
    let _guard = FileLock::acquire(&lock_path, 5_000)?;

    let mut state = load_stability_unlocked(&path)?;
    let key = failure_key(goal_id, node);
    let entry = state.failures.entry(key).or_default();
    entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
    entry.last_reason = reason.chars().take(240).collect();
    entry.last_at = read_now()?;
    let count = entry.consecutive_failures;
    save_stability_unlocked(repo_root, &path, &state)?;
    Ok(count)
}

/// Clears the consecutive failure counter for `(goal_id, node)` atomically.
pub fn reset_node_failures(repo_root: &Path, goal_id: u64, node: &str) -> Result<()> {
    let path = stability_state_path(repo_root);
    if !path.is_file() {
        return Ok(());
    }
    let lock_path = path.with_extension("json.lock");
    let _guard = FileLock::acquire(&lock_path, 5_000)?;

    let mut state = load_stability_unlocked(&path)?;
    let key = failure_key(goal_id, node);
    if state.failures.remove(&key).is_some() {
        save_stability_unlocked(repo_root, &path, &state)?;
    }
    Ok(())
}

/// Loads all currently tracked circuit-breaker states.
pub fn load_stability_state(repo_root: &Path) -> Result<StabilityState> {
    let path = stability_state_path(repo_root);
    load_stability_unlocked(&path)
}

/// Checks whether multiple leases expired simultaneously without any active leases (systemic outage).
pub fn check_mass_expiry(policy: &Value, state: &RepoState, now: i64) -> Option<Value> {
    let cfg = StabilityConfig::from_policy(policy);
    let mut expired_count = 0usize;
    let mut active_count = 0usize;
    let mut expired_items = Vec::new();

    for lease in state.leases.values() {
        if lease.abandoned {
            continue;
        }
        if lease.is_expired(now) {
            expired_count += 1;
            expired_items.push(json!({
                "goal": lease.goal,
                "node": lease.node,
                "holder": lease.holder,
                "attempt": lease.attempt,
            }));
        } else {
            active_count += 1;
        }
    }

    if active_count == 0 && expired_count >= cfg.mass_expiry_threshold {
        Some(json!({
            "code": ErrorCode::MassExpiry.as_str(),
            "expired_count": expired_count,
            "threshold": cfg.mass_expiry_threshold,
            "leases": expired_items,
        }))
    } else {
        None
    }
}

fn load_stability_unlocked(path: &Path) -> Result<StabilityState> {
    if !path.is_file() {
        return Ok(StabilityState::default());
    }
    let bytes = std::fs::read(path).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed reading stability state {}: {e}", path.display()),
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Validation,
            format!("corrupt stability state {}: {e}", path.display()),
        )
    })
}

fn save_stability_unlocked(repo_root: &Path, path: &Path, state: &StabilityState) -> Result<()> {
    let rt_ignore = repo_root.join(".zzzops").join("runtime").join(".gitignore");
    if !rt_ignore.exists() {
        let _ = atomic_write(&rt_ignore, b"*\n");
    }
    let encoded = serde_json::to_vec_pretty(state).map_err(|e| {
        Refused::new(
            ErrorCode::EngineBug,
            format!("failed serializing stability state: {e}"),
        )
    })?;
    atomic_write(path, &encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn crash_loop_trips_and_resets_cleanly() {
        let tmp = TempDir::new().unwrap();
        let pol = json!({"settings": {"stability": {"max_consecutive_failures": 3}}});
        assert!(check_crash_loop(tmp.path(), &pol, 1, "implement").is_ok());

        record_node_failure(tmp.path(), 1, "implement", "timeout 1").unwrap();
        record_node_failure(tmp.path(), 1, "implement", "timeout 2").unwrap();
        assert!(check_crash_loop(tmp.path(), &pol, 1, "implement").is_ok());

        record_node_failure(tmp.path(), 1, "implement", "timeout 3").unwrap();
        let err = check_crash_loop(tmp.path(), &pol, 1, "implement").unwrap_err();
        assert_eq!(err.code, ErrorCode::CrashLoop);

        reset_node_failures(tmp.path(), 1, "implement").unwrap();
        assert!(check_crash_loop(tmp.path(), &pol, 1, "implement").is_ok());
    }
}
