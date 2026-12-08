//! Native Rust QualityLayer: changed-file scanners, SARIF parsing, receipts, and Done-means attestations.

pub mod done_means;
pub mod receipts;
pub mod sarif;
pub mod scanners;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityConfig {
    pub enabled: bool,
    pub run_in_checks: bool,
    pub fail_on_blocking: bool,
    pub require_external_scanners: bool,
    pub builtin_only: bool,
    pub max_findings: usize,
}

impl Default for QualityConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            run_in_checks: true,
            fail_on_blocking: true,
            require_external_scanners: false,
            builtin_only: false,
            max_findings: 200,
        }
    }
}

impl QualityConfig {
    /// Parses `settings.quality` from `POLICY.json` with deterministic defaults.
    pub fn from_policy(policy: &Value) -> Self {
        let mut cfg = Self::default();
        let Some(q) = policy
            .get("settings")
            .and_then(|s| s.get("quality"))
            .and_then(Value::as_object)
        else {
            return cfg;
        };
        if let Some(v) = q.get("enabled").and_then(Value::as_bool) {
            cfg.enabled = v;
        }
        if let Some(v) = q.get("run_in_checks").and_then(Value::as_bool) {
            cfg.run_in_checks = v;
        }
        if let Some(v) = q.get("fail_on_blocking").and_then(Value::as_bool) {
            cfg.fail_on_blocking = v;
        }
        if let Some(v) = q.get("require_external_scanners").and_then(Value::as_bool) {
            cfg.require_external_scanners = v;
        }
        if let Some(v) = q.get("builtin_only").and_then(Value::as_bool) {
            cfg.builtin_only = v;
        }
        if let Some(v) = q.get("max_findings").and_then(Value::as_u64) {
            cfg.max_findings = (v as usize).clamp(1, 2000);
        }
        cfg
    }
}
