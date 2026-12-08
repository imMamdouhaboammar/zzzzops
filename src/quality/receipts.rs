//! Cryptographically verifiable `CheckReceipt` storage and standing verification.

use crate::canon::{hash_value, read_now};
use crate::error::{ErrorCode, Refused, Result};
use crate::fs_lock::FileLock;
use crate::git::atomic_write;
use crate::quality::sarif::QualityFinding;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckReceipt {
    pub goal_id: u64,
    pub node: String,
    pub attempt: u64,
    pub code_tree: String,
    pub commands: Vec<String>,
    pub commands_passed: bool,
    pub quality_passed: bool,
    pub all_checked: bool,
    pub findings: Vec<QualityFinding>,
    pub elapsed_ms: u64,
    pub timestamp: i64,
    pub receipt_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStanding {
    Valid,
    StaleCodeChanged,
    TamperedHash,
}

pub fn receipts_path(repo_root: &Path, goal_id: u64) -> PathBuf {
    repo_root
        .join(".zzzops")
        .join("runtime")
        .join(format!("g{goal_id}"))
        .join("receipts.json")
}

/// Computes canonical SHA-256 over the receipt body (excluding `receipt_sha256`).
pub fn compute_receipt_hash(receipt: &CheckReceipt) -> String {
    let basis = json!({
        "goal_id": receipt.goal_id,
        "node": receipt.node,
        "attempt": receipt.attempt,
        "code_tree": receipt.code_tree,
        "commands": receipt.commands,
        "commands_passed": receipt.commands_passed,
        "quality_passed": receipt.quality_passed,
        "all_checked": receipt.all_checked,
        "findings": receipt.findings,
        "elapsed_ms": receipt.elapsed_ms,
        "timestamp": receipt.timestamp,
    });
    hash_value(&basis)
}

/// Finalizes and persists a `CheckReceipt` atomically under an advisory lock.
pub fn save_receipt(
    repo_root: &Path,
    goal_id: u64,
    mut receipt: CheckReceipt,
) -> Result<CheckReceipt> {
    if receipt.timestamp == 0 {
        receipt.timestamp = read_now()?;
    }
    receipt.receipt_sha256 = compute_receipt_hash(&receipt);

    let path = receipts_path(repo_root, goal_id);
    let lock_path = path.with_extension("json.lock");
    let _guard = FileLock::acquire(&lock_path, 5_000)?;

    let mut existing = load_receipts_unlocked(&path)?;
    existing.push(receipt.clone());

    let encoded = serde_json::to_vec_pretty(&existing).map_err(|e| {
        Refused::new(
            ErrorCode::EngineBug,
            format!("failed serializing receipts: {e}"),
        )
    })?;
    atomic_write(&path, &encoded)?;
    Ok(receipt)
}

/// Loads all recorded `CheckReceipt` entries for `goal_id`.
pub fn load_receipts(repo_root: &Path, goal_id: u64) -> Result<Vec<CheckReceipt>> {
    let path = receipts_path(repo_root, goal_id);
    load_receipts_unlocked(&path)
}

fn load_receipts_unlocked(path: &Path) -> Result<Vec<CheckReceipt>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let bytes = std::fs::read(path).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed reading receipts {}: {e}", path.display()),
        )
    })?;
    let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Validation,
            format!("corrupt receipts JSON {}: {e}", path.display()),
        )
    })?;
    serde_json::from_value(val).map_err(|e| {
        Refused::new(
            ErrorCode::Validation,
            format!("invalid receipt schema {}: {e}", path.display()),
        )
    })
}

/// Verifies receipt hash integrity and checks whether `code_tree` still matches current code.
pub fn verify_receipt_standing(receipt: &CheckReceipt, current_code_tree: &str) -> ReceiptStanding {
    let expected = compute_receipt_hash(receipt);
    if receipt.receipt_sha256 != expected {
        return ReceiptStanding::TamperedHash;
    }
    if receipt.code_tree != current_code_tree {
        return ReceiptStanding::StaleCodeChanged;
    }
    ReceiptStanding::Valid
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn receipt_standing_detects_valid_stale_and_tampered() {
        let tmp = TempDir::new().unwrap();
        let draft = CheckReceipt {
            goal_id: 1,
            node: "run_tests".into(),
            attempt: 1,
            code_tree: "tree_aaa".into(),
            commands: vec!["cargo test".into()],
            commands_passed: true,
            quality_passed: true,
            all_checked: true,
            findings: vec![],
            elapsed_ms: 42,
            timestamp: 1_760_000_000,
            receipt_sha256: String::new(),
        };
        let saved = save_receipt(tmp.path(), 1, draft).unwrap();
        assert_eq!(
            verify_receipt_standing(&saved, "tree_aaa"),
            ReceiptStanding::Valid
        );
        assert_eq!(
            verify_receipt_standing(&saved, "tree_bbb"),
            ReceiptStanding::StaleCodeChanged
        );

        let mut tampered = saved.clone();
        tampered.commands_passed = false;
        assert_eq!(
            verify_receipt_standing(&tampered, "tree_aaa"),
            ReceiptStanding::TamperedHash
        );
    }
}
