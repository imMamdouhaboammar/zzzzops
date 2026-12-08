//! Lease commit formatting, parsing, expiry, and ref helpers (SPEC §3.8, §4.12).

use crate::canon::canonical_bytes;
use crate::schema::{holder_re, START_REASONS};
use rand::Rng;
use serde_json::{Map, Value};

#[derive(Debug, Clone)]
pub struct Lease {
    pub goal: u64,
    pub node: String,
    pub attempt: u64,
    pub holder: String,
    pub reason: String,
    pub timeout: i64,
    pub last_active: i64,
    pub claimed_at: Option<i64>,
    pub work: Option<String>,
    pub input_fp: String,
    pub fp_parts: Map<String, Value>,
    pub prompt: Option<String>,
    pub nonce: String,
    pub tip: String,
    pub abandoned: bool,
}

impl Lease {
    pub fn is_expired(&self, now: i64) -> bool {
        self.abandoned || (now - self.last_active) >= self.timeout
    }
}

pub fn lease_ref(ns: &str, goal: u64, node: &str) -> String {
    format!("refs/heads/{ns}/lease/g{goal}/{node}")
}

/// Formats a lease/renew/abandon empty-tree commit message.
#[allow(clippy::too_many_arguments)]
pub fn format_lease_message(
    kind: &str,
    goal: u64,
    node: &str,
    attempt: u64,
    holder: &str,
    reason: &str,
    timeout: i64,
    work: Option<&str>,
    input_fp: &str,
    fp_parts: &Map<String, Value>,
    prompt: Option<&str>,
    nonce: Option<&str>,
) -> String {
    let subject_prefix = match kind {
        "renew" => "zzzops renew",
        "abandon" => "zzzops abandon",
        _ => "zzzops lease",
    };
    let nonce_str = nonce.map(String::from).unwrap_or_else(random_nonce);
    let fp_json = String::from_utf8(canonical_bytes(&Value::Object(fp_parts.clone())))
        .unwrap_or_else(|_| "{}".into());
    format!(
        "{subject_prefix} G{goal} {node}\n\n\
         Goal: {goal}\n\
         Node: {node}\n\
         Attempt: {attempt}\n\
         Holder: {holder}\n\
         Reason: {reason}\n\
         Timeout: {timeout}\n\
         Work: {}\n\
         Input-Fp: {input_fp}\n\
         Fp-Parts: {fp_json}\n\
         Prompt: {}\n\
         Nonce: {nonce_str}\n",
        work.unwrap_or("-"),
        prompt.unwrap_or("-")
    )
}

/// Parses a lease commit message and timestamps into a validated `Lease`.
pub fn parse_lease_commit(
    message: &str,
    tip: &str,
    last_active: i64,
    claimed_at: Option<i64>,
) -> Option<Lease> {
    let mut lines = message.lines();
    let subject = lines.next()?;
    let abandoned = subject.starts_with("zzzops abandon ");
    if !subject.starts_with("zzzops lease ") && !subject.starts_with("zzzops renew ") && !abandoned
    {
        return None;
    }
    let mut fields = std::collections::BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(": ") {
            fields
                .entry(k.trim().to_string())
                .or_insert_with(|| v.trim().to_string());
        }
    }
    let goal = fields.get("Goal")?.parse::<u64>().ok()?;
    let node = fields.get("Node")?.clone();
    let attempt = fields.get("Attempt")?.parse::<u64>().ok()?;
    let holder = fields.get("Holder")?.clone();
    let reason = fields.get("Reason")?.clone();
    let timeout = fields.get("Timeout")?.parse::<i64>().ok()?;
    let work_raw = fields.get("Work")?;
    let input_fp = fields.get("Input-Fp")?.clone();
    let fp_parts: Map<String, Value> = serde_json::from_str(fields.get("Fp-Parts")?).ok()?;
    let prompt_raw = fields.get("Prompt")?;
    let nonce = fields.get("Nonce")?.clone();

    if attempt < 1
        || timeout < 0
        || !holder_re().is_match(&holder)
        || !START_REASONS.contains(&reason.as_str())
    {
        return None;
    }

    Some(Lease {
        goal,
        node,
        attempt,
        holder,
        reason,
        timeout,
        last_active,
        claimed_at,
        work: if work_raw == "-" {
            None
        } else {
            Some(work_raw.clone())
        },
        input_fp,
        fp_parts,
        prompt: if prompt_raw == "-" {
            None
        } else {
            Some(prompt_raw.clone())
        },
        nonce,
        tip: tip.to_string(),
        abandoned,
    })
}

fn random_nonce() -> String {
    let mut buf = [0_u8; 8];
    rand::rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_lease_message() {
        let mut parts = Map::new();
        parts.insert("spec".into(), json!("v1:sha256:abc"));
        let msg = format_lease_message(
            "lease",
            42,
            "design",
            1,
            "claude:w1",
            "new",
            7200,
            Some("deadbeef"),
            "v1:sha256:1234",
            &parts,
            Some("v1:sha256:9999"),
            Some("fixednonce"),
        );
        let parsed = parse_lease_commit(&msg, "tip1", 1000, Some(1000)).unwrap();
        assert_eq!(parsed.goal, 42);
        assert_eq!(parsed.node, "design");
        assert_eq!(parsed.attempt, 1);
        assert!(!parsed.abandoned);
        assert!(!parsed.is_expired(1005));
        assert!(parsed.is_expired(9000));
    }
}
