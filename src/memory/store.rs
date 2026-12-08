//! JSONL persistent memory store with idempotent deduplication, BM25 ranking, and export/import.

use crate::canon::{hash_value, iso, read_now};
use crate::error::{ErrorCode, Refused, Result};
use crate::fs_lock::FileLock;
use crate::git::atomic_write;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Lesson,
    Failure,
    Decision,
    Pattern,
    Security,
}

impl MemoryKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lesson" => Ok(Self::Lesson),
            "failure" => Ok(Self::Failure),
            "decision" => Ok(Self::Decision),
            "pattern" => Ok(Self::Pattern),
            "security" => Ok(Self::Security),
            other => Err(Refused::new(
                ErrorCode::Validation,
                format!("unknown memory kind {other:?}; expected lesson|failure|decision|pattern|security"),
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lesson => "lesson",
            Self::Failure => "failure",
            Self::Decision => "decision",
            Self::Pattern => "pattern",
            Self::Security => "security",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryEntry {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub paths: Vec<String>,
    pub goal_id: Option<u64>,
    pub node: Option<String>,
    pub content_hash: String,
    pub created_at: String,
    pub superseded_by: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewMemory {
    pub kind: MemoryKind,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
    pub paths: Vec<String>,
    pub goal_id: Option<u64>,
    pub node: Option<String>,
}

pub fn memory_store_path(repo_root: &Path) -> PathBuf {
    repo_root
        .join(".zzzops")
        .join("memory")
        .join("lessons.jsonl")
}

/// Adds a memory entry idempotently using canonical `(kind, title, body)` hashing.
pub fn add_memory(repo_root: &Path, draft: NewMemory) -> Result<(MemoryEntry, bool)> {
    if draft.title.trim().is_empty() || draft.body.trim().is_empty() {
        return Err(Refused::new(
            ErrorCode::Validation,
            "memory title and body must be non-empty",
        ));
    }

    let kind_str = draft.kind.as_str().to_string();
    let title = draft.title.trim().to_string();
    let body = draft.body.trim().to_string();
    let content_hash = hash_value(&json!({
        "kind": kind_str,
        "title": title,
        "body": body,
    }));

    let path = memory_store_path(repo_root);
    let lock_path = path.with_extension("jsonl.lock");
    let _guard = FileLock::acquire(&lock_path, 5_000)?;

    let mut entries = load_all_unlocked(&path)?;
    if let Some(existing) = entries.iter().find(|e| e.content_hash == content_hash) {
        return Ok((existing.clone(), true));
    }

    let now = read_now()?;
    let id = format!("mem-{}", &content_hash[..12]);
    let entry = MemoryEntry {
        id,
        kind: kind_str,
        title,
        body,
        tags: draft.tags,
        paths: draft.paths,
        goal_id: draft.goal_id,
        node: draft.node,
        content_hash,
        created_at: iso(now),
        superseded_by: None,
    };
    entries.push(entry.clone());
    save_all_unlocked(repo_root, &path, &entries)?;
    Ok((entry, false))
}

/// Lists non-superseded memory entries, optionally filtered by `kind`.
pub fn list_memories(
    repo_root: &Path,
    kind_filter: Option<MemoryKind>,
    limit: usize,
) -> Result<Vec<MemoryEntry>> {
    let path = memory_store_path(repo_root);
    let entries = load_all_unlocked(&path)?;
    let mut filtered: Vec<MemoryEntry> = entries
        .into_iter()
        .filter(|e| e.superseded_by.is_none())
        .filter(|e| kind_filter.is_none_or(|k| e.kind == k.as_str()))
        .collect();
    filtered.reverse();
    filtered.truncate(limit);
    Ok(filtered)
}

/// Searches memories using pure-Rust BM25-weighted token overlap + path-prefix & tag boosts.
pub fn search_memories(
    repo_root: &Path,
    query: &str,
    paths: &[String],
    limit: usize,
) -> Result<Vec<MemoryEntry>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let path = memory_store_path(repo_root);
    let entries: Vec<MemoryEntry> = load_all_unlocked(&path)?
        .into_iter()
        .filter(|e| e.superseded_by.is_none())
        .collect();
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    let query_tokens = tokenize(query);
    let doc_tokens: Vec<Vec<String>> = entries
        .iter()
        .map(|e| {
            let mut toks = tokenize(&e.title);
            toks.extend(tokenize(&e.body));
            for t in &e.tags {
                toks.extend(tokenize(t));
            }
            toks
        })
        .collect();

    let n_docs = entries.len() as f64;
    let avg_dl = (doc_tokens.iter().map(Vec::len).sum::<usize>() as f64 / n_docs).max(1.0);

    let mut df: BTreeMap<String, usize> = BTreeMap::new();
    for toks in &doc_tokens {
        let uniq: BTreeSet<&String> = toks.iter().collect();
        for tok in uniq {
            *df.entry(tok.clone()).or_insert(0) += 1;
        }
    }

    let mut scored: Vec<(i64, usize, MemoryEntry)> = Vec::new();
    for (idx, (entry, toks)) in entries.iter().zip(doc_tokens.iter()).enumerate() {
        let dl = toks.len() as f64;
        let mut tf_map: BTreeMap<&str, usize> = BTreeMap::new();
        for tok in toks {
            *tf_map.entry(tok.as_str()).or_insert(0) += 1;
        }

        let mut score = 0.0_f64;
        let k1 = 1.2_f64;
        let b = 0.75_f64;
        for q in &query_tokens {
            let tf = *tf_map.get(q.as_str()).unwrap_or(&0) as f64;
            if tf > 0.0 {
                let doc_freq = *df.get(q).unwrap_or(&0) as f64;
                let idf = ((n_docs - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                let denom = tf + k1 * (1.0 - b + b * (dl / avg_dl));
                score += idf * ((tf * (k1 + 1.0)) / denom);
            }
            if entry.tags.iter().any(|t| t.eq_ignore_ascii_case(q)) {
                score += 1.5;
            }
        }

        for qp in paths {
            for ep in &entry.paths {
                if qp == ep || qp.starts_with(ep) || ep.starts_with(qp) {
                    score += 3.0;
                }
            }
        }

        if query_tokens.is_empty() && paths.is_empty() {
            score = 1.0;
        }

        if score > 0.0 {
            let scaled = (score * 10_000.0).round() as i64;
            scored.push((scaled, idx, entry.clone()));
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    Ok(scored.into_iter().take(limit).map(|(_, _, e)| e).collect())
}

/// Exports active memory entries as deterministic JSONL to `dest`.
pub fn export_memories(repo_root: &Path, dest: &Path) -> Result<usize> {
    let entries = load_all_unlocked(&memory_store_path(repo_root))?;
    let mut out = String::new();
    for entry in &entries {
        let line = serde_json::to_string(entry).map_err(|e| {
            Refused::new(
                ErrorCode::EngineBug,
                format!("failed serializing memory: {e}"),
            )
        })?;
        out.push_str(&line);
        out.push('\n');
    }
    atomic_write(dest, out.as_bytes())?;
    Ok(entries.len())
}

/// Imports memory entries from a JSONL file idempotently (deduplicating by `content_hash`).
pub fn import_memories(repo_root: &Path, src: &Path) -> Result<(usize, usize)> {
    let text = std::fs::read_to_string(src).map_err(|e| {
        Refused::new(
            ErrorCode::Usage,
            format!("failed reading memory import {}: {e}", src.display()),
        )
    })?;
    let mut incoming = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: MemoryEntry = serde_json::from_str(trimmed).map_err(|e| {
            Refused::new(
                ErrorCode::Validation,
                format!("invalid JSONL on line {}: {e}", idx + 1),
            )
        })?;
        incoming.push(entry);
    }

    let path = memory_store_path(repo_root);
    let lock_path = path.with_extension("jsonl.lock");
    let _guard = FileLock::acquire(&lock_path, 5_000)?;

    let mut existing = load_all_unlocked(&path)?;
    let mut hashes: BTreeSet<String> = existing.iter().map(|e| e.content_hash.clone()).collect();
    let mut imported = 0usize;
    let mut skipped = 0usize;

    for entry in incoming {
        if hashes.insert(entry.content_hash.clone()) {
            existing.push(entry);
            imported += 1;
        } else {
            skipped += 1;
        }
    }
    save_all_unlocked(repo_root, &path, &existing)?;
    Ok((imported, skipped))
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s.len() >= 2)
        .collect()
}

fn load_all_unlocked(path: &Path) -> Result<Vec<MemoryEntry>> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed reading memory store {}: {e}", path.display()),
        )
    })?;
    let mut entries = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: MemoryEntry = serde_json::from_str(trimmed).map_err(|e| {
            Refused::new(
                ErrorCode::Validation,
                format!("corrupt memory entry at line {}: {e}", idx + 1),
            )
        })?;
        entries.push(entry);
    }
    Ok(entries)
}

fn save_all_unlocked(repo_root: &Path, path: &Path, entries: &[MemoryEntry]) -> Result<()> {
    let ignore_path = repo_root.join(".zzzops").join("memory").join(".gitignore");
    if !ignore_path.exists() {
        let _ = atomic_write(&ignore_path, b"*\n");
    }
    let mut buf = String::new();
    for e in entries {
        let line = serde_json::to_string(e).map_err(|err| {
            Refused::new(
                ErrorCode::EngineBug,
                format!("failed serializing memory entry: {err}"),
            )
        })?;
        buf.push_str(&line);
        buf.push('\n');
    }
    atomic_write(path, buf.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn memory_add_dedup_search_and_export_import() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        let (e1, dup1) = add_memory(
            root,
            NewMemory {
                kind: MemoryKind::Lesson,
                title: "Guard CAS push races".into(),
                body: "Always pass force-with-lease on goal ref updates.".into(),
                tags: vec!["git".into(), "cas".into()],
                paths: vec!["src/git/store.rs".into()],
                goal_id: Some(1),
                node: Some("implement".into()),
            },
        )
        .unwrap();
        assert!(!dup1);

        let (e1_dup, dup2) = add_memory(
            root,
            NewMemory {
                kind: MemoryKind::Lesson,
                title: "Guard CAS push races".into(),
                body: "Always pass force-with-lease on goal ref updates.".into(),
                tags: vec!["git".into()],
                paths: vec![],
                goal_id: Some(1),
                node: None,
            },
        )
        .unwrap();
        assert!(dup2);
        assert_eq!(e1.id, e1_dup.id);

        add_memory(
            root,
            NewMemory {
                kind: MemoryKind::Security,
                title: "Redact secrets in SARIF".into(),
                body: "Never print raw API keys in scanner diagnostics.".into(),
                tags: vec!["security".into()],
                paths: vec!["src/quality/sarif.rs".into()],
                goal_id: Some(2),
                node: None,
            },
        )
        .unwrap();

        let hits = search_memories(
            root,
            "CAS force-with-lease",
            &["src/git/store.rs".into()],
            3,
        )
        .unwrap();
        assert_eq!(hits[0].title, "Guard CAS push races");

        let export_file = tmp.path().join("export.jsonl");
        let count = export_memories(root, &export_file).unwrap();
        assert_eq!(count, 2);

        let tmp2 = TempDir::new().unwrap();
        let (imported, skipped) = import_memories(tmp2.path(), &export_file).unwrap();
        assert_eq!(imported, 2);
        assert_eq!(skipped, 0);
        let (_, skipped2) = import_memories(tmp2.path(), &export_file).unwrap();
        assert_eq!(skipped2, 2);
    }
}
