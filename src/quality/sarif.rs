//! SARIF 2.1.0 parser, root-containment verification, and secret redaction.

use crate::error::{ErrorCode, Refused, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QualityFinding {
    pub id: String,
    pub scanner: String,
    pub kind: String,
    pub rule: String,
    pub severity: String,
    pub blocking: bool,
    pub message: String,
    pub path: String,
    pub line: u64,
    pub end_line: u64,
}

/// Checks whether `candidate` stays strictly inside `root`, rejecting path traversal and escaping symlinks.
pub fn is_within_root(root: &Path, candidate: &Path) -> bool {
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return false;
    };
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canon_root.join(candidate)
    };
    let normalized = normalize_lexical(&joined);
    if !normalized.starts_with(&canon_root) {
        return false;
    }

    // Walk up to the deepest existing ancestor to resolve symlinks safely.
    let mut probe = normalized.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name() else {
            return false;
        };
        tail.push(name.to_os_string());
        let Some(parent) = probe.parent() else {
            return false;
        };
        probe = parent;
    }
    let Ok(mut resolved) = std::fs::canonicalize(probe) else {
        return false;
    };
    for seg in tail.into_iter().rev() {
        resolved.push(seg);
    }
    resolved.starts_with(&canon_root)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Redacts sensitive credential tokens so secrets never appear verbatim in findings or logs.
pub fn redact_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "***".to_string();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 2..].iter().collect();
    format!("{prefix}***{suffix}")
}

/// Parses SARIF 2.1.0 JSON bytes into bounded, root-contained `QualityFinding` entries.
pub fn parse_sarif(
    bytes: &[u8],
    scanner: &str,
    kind: &str,
    root: &Path,
    max_findings: usize,
) -> Result<(Vec<QualityFinding>, bool)> {
    let doc: Value = serde_json::from_slice(bytes).map_err(|e| {
        Refused::new(
            ErrorCode::OpError,
            format!("invalid SARIF output from {scanner}: {e}"),
        )
    })?;

    let mut findings = Vec::new();
    let mut truncated = false;

    let Some(runs) = doc.get("runs").and_then(Value::as_array) else {
        return Ok((findings, truncated));
    };

    for run in runs {
        let Some(results) = run.get("results").and_then(Value::as_array) else {
            continue;
        };
        for result in results {
            if findings.len() >= max_findings {
                truncated = true;
                break;
            }
            let rule = result
                .get("ruleId")
                .and_then(Value::as_str)
                .unwrap_or("unknown-rule")
                .to_string();
            let level = result
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or("warning");
            let blocking = level.eq_ignore_ascii_case("error");
            let raw_msg = result
                .get("message")
                .and_then(|m| m.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("scanner finding");
            let message = if kind == "secrets" {
                format!("Secret detected by {scanner} ({rule})")
            } else {
                raw_msg.chars().take(400).collect()
            };

            let loc = result
                .get("locations")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|l| l.get("physicalLocation"));
            let raw_uri = loc
                .and_then(|p| p.get("artifactLocation"))
                .and_then(|a| a.get("uri"))
                .and_then(Value::as_str)
                .unwrap_or(".");
            let cleaned_uri = raw_uri
                .strip_prefix("file://")
                .unwrap_or(raw_uri)
                .trim_start_matches("./");

            if !is_within_root(root, Path::new(cleaned_uri)) {
                continue;
            }

            let region = loc.and_then(|p| p.get("region"));
            let line = region
                .and_then(|r| r.get("startLine"))
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let end_line = region
                .and_then(|r| r.get("endLine"))
                .and_then(Value::as_u64)
                .unwrap_or(line);

            let seq = findings.len() + 1;
            findings.push(QualityFinding {
                id: format!("{scanner}:{kind}:{seq}"),
                scanner: scanner.to_string(),
                kind: kind.to_string(),
                rule,
                severity: level.to_ascii_lowercase(),
                blocking,
                message,
                path: cleaned_uri.to_string(),
                line,
                end_line,
            });
        }
    }

    Ok((findings, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn redacts_secrets_without_exposing_middle() {
        assert_eq!(redact_secret("short"), "***");
        assert_eq!(redact_secret("AKIAIOSFODNN7EXAMPLE"), "AKIA***LE");
    }

    #[test]
    fn sarif_parser_rejects_path_traversal_and_maps_levels() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/app.ts"), "x\n").unwrap();

        let sarif = serde_json::json!({
            "version": "2.1.0",
            "runs": [{
                "results": [
                    {
                        "ruleId": "no-eval",
                        "level": "error",
                        "message": {"text": "Avoid eval"},
                        "locations": [{"physicalLocation": {
                            "artifactLocation": {"uri": "src/app.ts"},
                            "region": {"startLine": 4, "endLine": 5}
                        }}]
                    },
                    {
                        "ruleId": "escape",
                        "level": "error",
                        "message": {"text": "Bad path"},
                        "locations": [{"physicalLocation": {
                            "artifactLocation": {"uri": "../../etc/passwd"},
                            "region": {"startLine": 1}
                        }}]
                    }
                ]
            }]
        });

        let (findings, truncated) = parse_sarif(
            &serde_json::to_vec(&sarif).unwrap(),
            "opengrep",
            "code",
            root,
            50,
        )
        .unwrap();
        assert!(!truncated);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].path, "src/app.ts");
        assert!(findings[0].blocking);
        assert_eq!(findings[0].line, 4);
        assert_eq!(findings[0].end_line, 5);
    }
}
