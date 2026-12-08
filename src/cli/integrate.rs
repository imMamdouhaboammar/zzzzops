//! Integrate zzzzops MCP server and Agent Skill into AI coding clients
//! (Antigravity, Claude Code, Codex, Cursor, OpenCode).

use crate::cli::GlobalOpts;
use crate::error::{ErrorCode, Refused, Result};
use clap::{Args, ValueEnum};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClientTarget {
    All,
    Antigravity,
    Claude,
    Codex,
    Cursor,
    Opencode,
}

impl ClientTarget {
    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Opencode => "opencode",
        }
    }

    fn concrete_all() -> &'static [ClientTarget] {
        &[
            Self::Antigravity,
            Self::Claude,
            Self::Codex,
            Self::Cursor,
            Self::Opencode,
        ]
    }
}

#[derive(Debug, Clone, Args)]
pub struct IntegrateArgs {
    /// Target AI clients to configure (defaults to `all` detected clients).
    #[arg(long = "client", value_enum, default_values_t = vec![ClientTarget::All])]
    pub clients: Vec<ClientTarget>,
    /// Override the zzzzops binary path written into MCP configs.
    #[arg(long)]
    pub binary: Option<PathBuf>,
    /// Override home directory (useful for testing or custom profiles).
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Skip installing or removing ~/.agents/skills/zzzzops/SKILL.md.
    #[arg(long)]
    pub skip_skill: bool,
    /// Remove zzzzops MCP entries and skill instead of installing.
    #[arg(long)]
    pub uninstall: bool,
    /// Preview changes without writing files.
    #[arg(long)]
    pub dry_run: bool,
}

const EMBEDDED_SKILL_MD: &str = r#"---
name: zzzzops
description: Git-native autonomous Rust Software Factory with QualityLayer scanning, isolated worktrees, worker leases, and persistent BM25 project memory. Use when coordinating multi-step engineering goals, running changed-file security/health scans, managing Done-means attestations, or dispatching parallel agent workers.
---

# zzzzops — Git-Native Software Factory

Use the `zzzzops_*` MCP tools (or `zzzzops` CLI) to coordinate durable, Git-native engineering goals without external databases.

## Core Workflow

1. **Bootstrap & Inspect**
   - `zzzzops_bootstrap`: Initialize `.zzzops/` policy, workflow, and prompts in a repo.
   - `zzzzops_doctor`: Verify repo, worktrees, leases, scanners, and stability health.
   - `zzzzops_next`: View prioritized eligible nodes, pending human decisions, and active leases.
   - `zzzzops_show`: Inspect a specific goal document, node states, and commit tip.

2. **Execute & Lease Management**
   - `zzzzops_new`: Create a durable Git-native goal from a JSON spec.
   - `zzzzops_start`: Claim a workflow node lease and receive its task card (with injected project memory).
   - `zzzzops_renew`: Renew an active lease and check for input drift.
   - `zzzzops_submit`: Submit completed node outputs or a blocked question.
   - `zzzzops_abandon`: Release an active lease so another worker can claim it.
   - `zzzzops_answer`: Record a fenced human decision or approval.

3. **QualityLayer & Attestation**
   - `zzzzops_quality_scan`: Run changed-file security and code-health scanners.
   - **Strict Rule**: `not_checked != clean`. Missing or timed-out external scanners report `not_checked`, never `clean`.
   - `zzzzops_attest`: Record a human-only attestation on a `user`-classified Done-means point.

4. **Persistent Project Memory & Factory**
   - `zzzzops_memory`: Add, search (BM25), list, export, or import lessons in `.zzzops/memory/lessons.jsonl`.
   - `zzzzops_factory_tick`: Advance one tick of the autonomous multi-worker factory supervisor.
"#;

pub fn run(_g: &GlobalOpts, args: IntegrateArgs) -> Result<Value> {
    let home = resolve_home(args.home.as_deref())?;
    let binary = resolve_binary(args.binary.as_deref())?;
    let binary_str = binary.to_string_lossy().to_string();

    let explicit_all = args.clients.contains(&ClientTarget::All);
    let targets: Vec<ClientTarget> = if explicit_all {
        ClientTarget::concrete_all().to_vec()
    } else {
        args.clients.clone()
    };

    let mut results = Vec::new();
    for target in targets {
        let res = apply_client_target(
            target,
            &home,
            &binary_str,
            explicit_all,
            args.uninstall,
            args.dry_run,
        )?;
        results.push(res);
    }

    let skill_result = if args.skip_skill {
        json!({
            "path": skill_path(&home).display().to_string(),
            "status": "skipped",
        })
    } else {
        apply_skill(&home, args.uninstall, args.dry_run)?
    };

    Ok(json!({
        "ok": true,
        "action": if args.uninstall { "uninstall" } else { "install" },
        "dry_run": args.dry_run,
        "binary": binary_str,
        "clients": results,
        "skill": skill_result,
    }))
}

fn resolve_home(override_home: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = override_home {
        return Ok(p.to_path_buf());
    }
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
        Refused::new(
            ErrorCode::Environment,
            "HOME environment variable is not set",
        )
    })
}

fn resolve_binary(override_bin: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = override_bin {
        return Ok(p.to_path_buf());
    }
    let exe = std::env::current_exe().map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed resolving current zzzzops executable: {e}"),
        )
    })?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn client_config_path(target: ClientTarget, home: &Path) -> PathBuf {
    match target {
        ClientTarget::Antigravity => home.join(".gemini/antigravity/mcp_config.json"),
        ClientTarget::Claude => home.join(".claude.json"),
        ClientTarget::Codex => home.join(".codex/config.toml"),
        ClientTarget::Cursor => home.join(".cursor/mcp.json"),
        ClientTarget::Opencode => home.join(".config/opencode/opencode.json"),
        ClientTarget::All => unreachable!("All is expanded before path resolution"),
    }
}

fn skill_path(home: &Path) -> PathBuf {
    home.join(".agents/skills/zzzzops/SKILL.md")
}

fn apply_client_target(
    target: ClientTarget,
    home: &Path,
    binary: &str,
    auto_detect: bool,
    uninstall: bool,
    dry_run: bool,
) -> Result<Value> {
    let path = client_config_path(target, home);
    let parent_exists = path.parent().map(|p| p.is_dir()).unwrap_or(false);
    let file_exists = path.exists();

    if auto_detect && !file_exists && !parent_exists {
        return Ok(json!({
            "client": target.as_str(),
            "path": path.display().to_string(),
            "status": "not_detected",
        }));
    }

    if uninstall && !file_exists {
        return Ok(json!({
            "client": target.as_str(),
            "path": path.display().to_string(),
            "status": "already_absent",
        }));
    }

    let status = match target {
        ClientTarget::Codex => update_codex_toml(&path, binary, uninstall, dry_run)?,
        ClientTarget::Opencode => update_opencode_json(&path, binary, uninstall, dry_run)?,
        ClientTarget::Antigravity | ClientTarget::Claude | ClientTarget::Cursor => {
            update_mcp_servers_json(&path, binary, uninstall, dry_run)?
        }
        ClientTarget::All => unreachable!(),
    };

    Ok(json!({
        "client": target.as_str(),
        "path": path.display().to_string(),
        "status": status,
    }))
}

fn update_mcp_servers_json(
    path: &Path,
    binary: &str,
    uninstall: bool,
    dry_run: bool,
) -> Result<&'static str> {
    let mut doc = read_json_object_or_empty(path)?;
    let desired = json!({
        "command": binary,
        "args": ["mcp"],
    });

    if uninstall {
        let removed = doc
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
            .and_then(|servers| servers.remove("zzzzops"))
            .is_some();
        if !removed {
            return Ok("unchanged");
        }
        if !dry_run {
            write_json_preserving_symlink(path, &Value::Object(doc))?;
        }
        return Ok(if dry_run { "would_remove" } else { "removed" });
    }

    let servers = doc
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(servers_obj) = servers.as_object_mut() else {
        return Err(Refused::new(
            ErrorCode::Validation,
            format!("mcpServers in {} is not a JSON object", path.display()),
        ));
    };

    if servers_obj.get("zzzzops") == Some(&desired) {
        return Ok("unchanged");
    }
    servers_obj.insert("zzzzops".to_string(), desired);

    if !dry_run {
        write_json_preserving_symlink(path, &Value::Object(doc))?;
    }
    Ok(if dry_run {
        "would_configure"
    } else {
        "configured"
    })
}

fn update_opencode_json(
    path: &Path,
    binary: &str,
    uninstall: bool,
    dry_run: bool,
) -> Result<&'static str> {
    let mut doc = read_json_object_or_empty(path)?;
    let desired = json!({
        "type": "local",
        "command": [binary, "mcp"],
        "enabled": true,
    });

    if uninstall {
        let removed = doc
            .get_mut("mcp")
            .and_then(Value::as_object_mut)
            .and_then(|servers| servers.remove("zzzzops"))
            .is_some();
        if !removed {
            return Ok("unchanged");
        }
        if !dry_run {
            write_json_preserving_symlink(path, &Value::Object(doc))?;
        }
        return Ok(if dry_run { "would_remove" } else { "removed" });
    }

    let servers = doc
        .entry("mcp".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(servers_obj) = servers.as_object_mut() else {
        return Err(Refused::new(
            ErrorCode::Validation,
            format!("mcp in {} is not a JSON object", path.display()),
        ));
    };

    if servers_obj.get("zzzzops") == Some(&desired) {
        return Ok("unchanged");
    }
    servers_obj.insert("zzzzops".to_string(), desired);

    if !dry_run {
        write_json_preserving_symlink(path, &Value::Object(doc))?;
    }
    Ok(if dry_run {
        "would_configure"
    } else {
        "configured"
    })
}

fn update_codex_toml(
    path: &Path,
    binary: &str,
    uninstall: bool,
    dry_run: bool,
) -> Result<&'static str> {
    let existing = if path.exists() {
        std::fs::read_to_string(path).map_err(|e| {
            Refused::new(
                ErrorCode::Environment,
                format!("failed reading {}: {e}", path.display()),
            )
        })?
    } else {
        String::new()
    };

    let escaped_bin = binary.replace('\\', "\\\\").replace('"', "\\\"");
    let block = format!("[mcp_servers.zzzzops]\ncommand = \"{escaped_bin}\"\nargs = [\"mcp\"]\n");

    let (without_section, had_section) = strip_toml_section(&existing, "[mcp_servers.zzzzops]");

    if uninstall {
        if !had_section {
            return Ok("unchanged");
        }
        if !dry_run {
            write_text_preserving_symlink(path, &without_section)?;
        }
        return Ok(if dry_run { "would_remove" } else { "removed" });
    }

    let mut updated = without_section;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    if !updated.is_empty() && !updated.ends_with("\n\n") {
        updated.push('\n');
    }
    updated.push_str(&block);

    if updated == existing {
        return Ok("unchanged");
    }

    if !dry_run {
        write_text_preserving_symlink(path, &updated)?;
    }
    Ok(if dry_run {
        "would_configure"
    } else {
        "configured"
    })
}

fn strip_toml_section(content: &str, header: &str) -> (String, bool) {
    let mut out = Vec::new();
    let mut in_target = false;
    let mut found = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if trimmed == header {
                in_target = true;
                found = true;
                continue;
            }
            in_target = false;
        }
        if !in_target {
            out.push(line);
        }
    }

    let mut joined = out.join("\n");
    while joined.ends_with("\n\n\n") {
        joined.pop();
    }
    if !joined.is_empty() && content.ends_with('\n') {
        joined.push('\n');
    }
    (joined, found)
}

fn apply_skill(home: &Path, uninstall: bool, dry_run: bool) -> Result<Value> {
    let path = skill_path(home);
    if uninstall {
        if !path.exists() {
            return Ok(json!({
                "path": path.display().to_string(),
                "status": "already_absent",
            }));
        }
        if !dry_run {
            std::fs::remove_file(&path).map_err(|e| {
                Refused::new(
                    ErrorCode::Environment,
                    format!("failed removing {}: {e}", path.display()),
                )
            })?;
        }
        return Ok(json!({
            "path": path.display().to_string(),
            "status": if dry_run { "would_remove" } else { "removed" },
        }));
    }

    if let Ok(existing) = std::fs::read_to_string(&path) {
        if existing == EMBEDDED_SKILL_MD {
            return Ok(json!({
                "path": path.display().to_string(),
                "status": "unchanged",
            }));
        }
    }

    if !dry_run {
        write_text_preserving_symlink(&path, EMBEDDED_SKILL_MD)?;
    }
    Ok(json!({
        "path": path.display().to_string(),
        "status": if dry_run { "would_install" } else { "installed" },
    }))
}

fn read_json_object_or_empty(path: &Path) -> Result<Map<String, Value>> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let bytes = std::fs::read(path).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed reading {}: {e}", path.display()),
        )
    })?;
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Validation,
            format!("invalid JSON in {}: {e}", path.display()),
        )
    })?;
    val.as_object().cloned().ok_or_else(|| {
        Refused::new(
            ErrorCode::Validation,
            format!("expected top-level JSON object in {}", path.display()),
        )
    })
}

fn resolve_write_target(path: &Path) -> PathBuf {
    if path.exists() {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

fn write_json_preserving_symlink(path: &Path, val: &Value) -> Result<()> {
    let mut rendered = serde_json::to_string_pretty(val).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed serializing JSON: {e}"),
        )
    })?;
    rendered.push('\n');
    write_text_preserving_symlink(path, &rendered)
}

fn write_text_preserving_symlink(path: &Path, content: &str) -> Result<()> {
    let target = resolve_write_target(path);
    if let Some(parent) = target.parent() {
        if !parent.is_dir() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Refused::new(
                    ErrorCode::Environment,
                    format!("failed creating directory {}: {e}", parent.display()),
                )
            })?;
        }
    }
    let tmp = target.with_extension("zzzzops.tmp");
    std::fs::write(&tmp, content.as_bytes()).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed writing {}: {e}", tmp.display()),
        )
    })?;
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Refused::new(
            ErrorCode::Environment,
            format!("failed replacing {}: {e}", target.display()),
        )
    })
}
