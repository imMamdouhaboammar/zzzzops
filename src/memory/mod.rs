//! Local persistent project memory with BM25 lexical/path relevance ranking.

pub mod store;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    pub enabled: bool,
    pub inject_top_k: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            inject_top_k: 3,
        }
    }
}

impl MemoryConfig {
    pub fn from_policy(policy: &Value) -> Self {
        let mut cfg = Self::default();
        let Some(m) = policy
            .get("settings")
            .and_then(|s| s.get("memory"))
            .and_then(Value::as_object)
        else {
            return cfg;
        };
        if let Some(v) = m.get("enabled").and_then(Value::as_bool) {
            cfg.enabled = v;
        }
        if let Some(v) = m.get("inject_top_k").and_then(Value::as_u64) {
            cfg.inject_top_k = (v as usize).min(10);
        }
        cfg
    }
}
