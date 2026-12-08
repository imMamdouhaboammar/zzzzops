//! Schema constants, regex helpers, and submodules for policy, workflow, and goal validation.

pub mod goal;
pub mod policy;
pub mod workflow;

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub const POLICY_SCHEMA: u64 = 2;
pub const WORKFLOW_SCHEMA: u64 = 1;
pub const GOAL_SCHEMAS: &[u64] = &[1, 2];

/// 256 KiB total serialized goal record ceiling (incorporating upstream PR #788).
pub const DOC_LIMIT: usize = 262_144;
pub const TEXT_LIMIT: usize = 4_096;
pub const SPEC_LIMIT: usize = 16_384;
pub const REVIEW_PATH: &str = ".zzzops/reviews";
pub const OWNER_QUESTION_PREFIX: &str = "owner question:";
pub const RESERVED_OUTPUT: &str = "responses";

pub const START_REASONS: &[&str] = &["new", "stale", "reopened", "retry", "not_ok", "upstream"];
pub const OUTPUT_TYPES: &[&str] = &[
    "text",
    "string",
    "sha",
    "int",
    "bool",
    "strings",
    "object",
    "list",
    "checkpoint",
    "artifact",
];
pub const KEYED_TYPES: &[&str] = &["object", "checkpoint", "artifact"];

pub fn node_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9_]*$").expect("valid regex"))
}

pub fn holder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9-]*:[A-Za-z0-9._/-]{1,96}$").expect("valid regex"))
}

pub fn sha_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9a-f]{40}$").expect("valid regex"))
}

pub fn finding_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[^.\[\]=\s]+$").expect("valid regex"))
}

pub fn request_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").expect("valid regex"))
}

pub fn ref_bad_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\.\.|//|@\{|[\x00-\x20~^:?*\[\\\x7f])").expect("valid regex"))
}

pub fn is_valid_ref_segment(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.ends_with(".lock")
        && !ref_bad_re().is_match(name)
}

pub fn is_material(finding: &Value) -> bool {
    finding.get("material").and_then(Value::as_bool) != Some(false)
}

pub fn is_owner_question(finding: &Value) -> bool {
    finding
        .get("text")
        .and_then(Value::as_str)
        .map(|s| s.to_ascii_lowercase().starts_with(OWNER_QUESTION_PREFIX))
        .unwrap_or(false)
}

pub fn get_dotted<'a>(obj: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut cur = obj;
    for part in dotted.split('.') {
        cur = cur.as_object()?.get(part)?;
    }
    Some(cur)
}
