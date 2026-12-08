//! Local project memory CLI verbs: `memory add|search|list|export|import`.

use crate::cli::{discover_git, parse_goal_id, GlobalOpts};
use crate::error::Result;
use crate::memory::store::{
    add_memory, export_memories, import_memories, list_memories, search_memories, MemoryKind,
    NewMemory,
};
use clap::{Args, Subcommand};
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Clone, Args)]
pub struct MemoryArgs {
    #[command(subcommand)]
    pub cmd: MemoryCmd,
}

#[derive(Debug, Clone, Subcommand)]
pub enum MemoryCmd {
    /// Add a project lesson, failure note, decision, pattern, or security rule.
    Add(MemoryAddArgs),
    /// Search project memories by lexical query and file path relevance.
    Search(MemorySearchArgs),
    /// List recent active project memories.
    List(MemoryListArgs),
    /// Export local memories to a JSONL file.
    Export(MemoryFileArgs),
    /// Import memories idempotently from a JSONL file.
    Import(MemoryFileArgs),
}

#[derive(Debug, Clone, Args)]
pub struct MemoryAddArgs {
    #[arg(long, default_value = "lesson")]
    pub kind: String,
    #[arg(long)]
    pub title: String,
    #[arg(long)]
    pub body: String,
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long = "path")]
    pub paths: Vec<String>,
    #[arg(long)]
    pub goal: Option<String>,
    #[arg(long)]
    pub node: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct MemorySearchArgs {
    pub query: String,
    #[arg(long = "path")]
    pub paths: Vec<String>,
    #[arg(long, default_value_t = 5)]
    pub limit: usize,
}

#[derive(Debug, Clone, Args)]
pub struct MemoryListArgs {
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
}

#[derive(Debug, Clone, Args)]
pub struct MemoryFileArgs {
    pub file: PathBuf,
}

pub fn run(g: &GlobalOpts, args: MemoryArgs) -> Result<Value> {
    let git = discover_git(g)?;
    match args.cmd {
        MemoryCmd::Add(a) => {
            let kind = MemoryKind::parse(&a.kind)?;
            let goal_id = match a.goal {
                Some(raw) => Some(parse_goal_id(&raw)?),
                None => None,
            };
            let (entry, deduplicated) = add_memory(
                &git.repo_root,
                NewMemory {
                    kind,
                    title: a.title,
                    body: a.body,
                    tags: a.tags,
                    paths: a.paths,
                    goal_id,
                    node: a.node,
                },
            )?;
            Ok(json!({
                "ok": true,
                "deduplicated": deduplicated,
                "entry": entry,
            }))
        }
        MemoryCmd::Search(s) => {
            let hits = search_memories(&git.repo_root, &s.query, &s.paths, s.limit)?;
            Ok(json!({
                "ok": true,
                "count": hits.len(),
                "entries": hits,
            }))
        }
        MemoryCmd::List(l) => {
            let kind = match l.kind {
                Some(ref k) => Some(MemoryKind::parse(k)?),
                None => None,
            };
            let entries = list_memories(&git.repo_root, kind, l.limit)?;
            Ok(json!({
                "ok": true,
                "count": entries.len(),
                "entries": entries,
            }))
        }
        MemoryCmd::Export(f) => {
            let exported = export_memories(&git.repo_root, &f.file)?;
            Ok(json!({
                "ok": true,
                "exported": exported,
                "file": f.file,
            }))
        }
        MemoryCmd::Import(f) => {
            let (imported, skipped) = import_memories(&git.repo_root, &f.file)?;
            Ok(json!({
                "ok": true,
                "imported": imported,
                "skipped": skipped,
                "file": f.file,
            }))
        }
    }
}
