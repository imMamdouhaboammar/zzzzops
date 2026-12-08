//! QualityLayer `Done means` contract parser and human-only `attest` persistence.

use crate::canon::read_now;
use crate::error::{ErrorCode, Refused, Result};
use crate::fs_lock::FileLock;
use crate::git::atomic_write;
use crate::quality::sarif::is_within_root;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DonePoint {
    pub n: u64,
    pub outcome: String,
    pub how: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoneVerdict {
    pub point: u64,
    /// `"pass" | "fail" | "user"`
    pub status: String,
    pub note: String,
    pub code_tree: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attestation {
    pub item: String,
    pub text: String,
    pub by: String,
    pub at: i64,
    pub evidence: Option<String>,
}

pub fn attestations_path(repo_root: &Path, goal_id: u64) -> PathBuf {
    repo_root
        .join(".zzzops")
        .join("runtime")
        .join(format!("g{goal_id}"))
        .join("attestations.json")
}

/// Extracts `Done means` points from a design markdown document.
pub fn parse_done_means(markdown: &str) -> Vec<DonePoint> {
    let mut in_section = false;
    let mut section_lines: Vec<&str> = Vec::new();

    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("## ") {
            if in_section {
                break;
            }
            if rest.trim().to_ascii_lowercase().starts_with("done means") {
                in_section = true;
            }
            continue;
        }
        if in_section {
            section_lines.push(trimmed);
        }
    }

    if section_lines.is_empty() {
        return Vec::new();
    }

    let mut points = Vec::new();
    let mut current: Option<DonePoint> = None;

    for line in section_lines {
        if let Some(rest) = line.strip_prefix("### ") {
            if let Some(prev) = current.take() {
                points.push(prev);
            }
            if let Some((num_str, outcome)) = rest.split_once('.') {
                if let Ok(n) = num_str.trim().parse::<u64>() {
                    current = Some(DonePoint {
                        n,
                        outcome: outcome.trim().to_string(),
                        how: String::new(),
                    });
                    continue;
                }
            }
            let n = (points.len() as u64) + 1;
            current = Some(DonePoint {
                n,
                outcome: rest.trim().to_string(),
                how: String::new(),
            });
            continue;
        }

        if let Some(ref mut cur) = current {
            if !line.is_empty() {
                let cleaned = line
                    .strip_prefix("How:")
                    .or_else(|| line.strip_prefix("how:"))
                    .unwrap_or(line)
                    .trim();
                if cur.how.is_empty() {
                    cur.how = cleaned.to_string();
                } else {
                    cur.how.push(' ');
                    cur.how.push_str(cleaned);
                }
            }
            continue;
        }

        // Fallback: numbered (`1. ...`) or checkbox (`- [ ] ...`) list items.
        if let Some(item) = parse_list_point(line, (points.len() as u64) + 1) {
            points.push(item);
        }
    }

    if let Some(last) = current.take() {
        points.push(last);
    }

    points
}

fn parse_list_point(line: &str, fallback_n: u64) -> Option<DonePoint> {
    if let Some(rest) = line
        .strip_prefix("- [ ] ")
        .or_else(|| line.strip_prefix("- [x] "))
        .or_else(|| line.strip_prefix("- [X] "))
    {
        return Some(DonePoint {
            n: fallback_n,
            outcome: rest.trim().to_string(),
            how: String::new(),
        });
    }
    if let Some((num_str, rest)) = line.split_once(". ") {
        if let Ok(n) = num_str.trim().parse::<u64>() {
            return Some(DonePoint {
                n,
                outcome: rest.trim().to_string(),
                how: String::new(),
            });
        }
    }
    None
}

/// Normalizes point specifier (`"3"`, `"done:3"`, `"done 3"`) into canonical `"done:<n>"` and `n`.
pub fn normalize_point_id(raw: &str) -> Result<(String, u64)> {
    let trimmed = raw.trim();
    let num_part = trimmed
        .strip_prefix("done:")
        .or_else(|| trimmed.strip_prefix("done "))
        .unwrap_or(trimmed)
        .trim();
    let n = num_part.parse::<u64>().map_err(|_| {
        Refused::new(
            ErrorCode::Validation,
            format!("invalid Done-means point {raw:?}; expected <n> or done:<n>"),
        )
    })?;
    if n == 0 {
        return Err(Refused::new(
            ErrorCode::Validation,
            "Done-means point numbers start at 1",
        ));
    }
    Ok((format!("done:{n}"), n))
}

/// Records a human attestation, strictly refusing non-`user` points and escaping evidence paths.
pub fn record_attestation(
    repo_root: &Path,
    goal_id: u64,
    verdicts: &[DoneVerdict],
    point_raw: &str,
    text: &str,
    by: &str,
    evidence: Option<&str>,
) -> Result<Attestation> {
    if text.trim().is_empty() {
        return Err(Refused::new(
            ErrorCode::Validation,
            "attestation text must be non-empty",
        ));
    }
    if !matches!(by, "you" | "agent") {
        return Err(Refused::new(
            ErrorCode::Validation,
            format!("invalid --by {by:?}; expected 'you' or 'agent'"),
        ));
    }

    let (item, n) = normalize_point_id(point_raw)?;
    let verdict = verdicts.iter().find(|v| v.point == n).ok_or_else(|| {
        Refused::new(
            ErrorCode::Validation,
            format!(
                "{item} has no verdict recorded; only points classified as 'user' can be attested"
            ),
        )
    })?;
    if verdict.status != "user" {
        return Err(Refused::new(
            ErrorCode::Validation,
            format!(
                "{item} is judged '{}' by automated/agent checks: only a point classified as 'user' can be attested",
                verdict.status
            ),
        ));
    }

    let clean_evidence = if let Some(ev) = evidence.filter(|s| !s.trim().is_empty()) {
        let norm = ev.trim().trim_start_matches("./").to_string();
        if !is_within_root(repo_root, Path::new(&norm)) {
            return Err(Refused::new(
                ErrorCode::Validation,
                format!("evidence path {ev:?} escapes repository root"),
            ));
        }
        Some(norm)
    } else {
        None
    };

    let att = Attestation {
        item: item.clone(),
        text: text.trim().to_string(),
        by: by.to_string(),
        at: read_now()?,
        evidence: clean_evidence,
    };

    let path = attestations_path(repo_root, goal_id);
    let lock_path = path.with_extension("json.lock");
    let _guard = FileLock::acquire(&lock_path, 5_000)?;

    let mut all = load_attestations_unlocked(&path)?;
    all.retain(|a| a.item != item);
    all.push(att.clone());

    let encoded = serde_json::to_vec_pretty(&all).map_err(|e| {
        Refused::new(
            ErrorCode::EngineBug,
            format!("failed serializing attestations: {e}"),
        )
    })?;
    atomic_write(&path, &encoded)?;
    Ok(att)
}

/// Loads all attestations recorded for `goal_id`.
pub fn load_attestations(repo_root: &Path, goal_id: u64) -> Result<Vec<Attestation>> {
    let path = attestations_path(repo_root, goal_id);
    load_attestations_unlocked(&path)
}

fn load_attestations_unlocked(path: &Path) -> Result<Vec<Attestation>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let bytes = std::fs::read(path).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed reading attestations {}: {e}", path.display()),
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Validation,
            format!("corrupt attestations JSON {}: {e}", path.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_done_means_headings_and_list_items() {
        let md = "# Design\n\n## Done means\n\n### 1. API returns 200\nHow: Integration test passes.\n\n### 2. Operator verifies staging\nHow: Confirm dashboard metrics.\n\n## Architecture\nDetails\n";
        let pts = parse_done_means(md);
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0].n, 1);
        assert_eq!(pts[0].outcome, "API returns 200");
        assert_eq!(pts[0].how, "Integration test passes.");
        assert_eq!(pts[1].n, 2);

        let list_md = "## Done means\n1. First check\n2. Second check\n";
        let list_pts = parse_done_means(list_md);
        assert_eq!(list_pts.len(), 2);
        assert_eq!(list_pts[0].outcome, "First check");
    }

    #[test]
    fn attest_allows_user_point_and_rejects_automated_point() {
        let tmp = TempDir::new().unwrap();
        let verdicts = vec![
            DoneVerdict {
                point: 1,
                status: "pass".into(),
                note: "auto test".into(),
                code_tree: "t1".into(),
            },
            DoneVerdict {
                point: 2,
                status: "user".into(),
                note: "manual check".into(),
                code_tree: "t1".into(),
            },
        ];

        let err = record_attestation(tmp.path(), 1, &verdicts, "1", "ok", "you", None).unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
        assert!(err.message.contains("only a point classified as 'user'"));

        let att = record_attestation(
            tmp.path(),
            1,
            &verdicts,
            "done:2",
            "Verified live",
            "you",
            None,
        )
        .unwrap();
        assert_eq!(att.item, "done:2");
        assert_eq!(load_attestations(tmp.path(), 1).unwrap().len(), 1);
    }
}
