//! Declarative agent adapter profiles (`claude`, `codex`, `gemini`, `nvidia-parallel`, `opencode`, `openreview`, `script`).

use crate::error::{ErrorCode, Refused, Result};
use crate::exec::{run_bounded_command, run_bounded_shell, BoundedExecOpts};
use crate::quality::scanners::discover_external_tool;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tempfile::TempDir;

pub const DEFAULT_NVIDIA_PARALLEL_MODEL: &str = "nvidia/nemotron-3.5-super-vl-120b-a12b";
pub const ULTRA_NVIDIA_PARALLEL_MODEL: &str = "nvidia/nemotron-3-ultra-550b-a55b";
const DEFAULT_NVIDIA_PARALLEL_MAX_TOKENS: u64 = 8192;

pub fn select_nvidia_model_for_card(card: &Value) -> &'static str {
    match card["capability"].as_str() {
        Some("architectural" | "reasoning") => ULTRA_NVIDIA_PARALLEL_MODEL,
        _ => DEFAULT_NVIDIA_PARALLEL_MODEL,
    }
}

fn resolve_nvidia_parallel_model_with_env(
    adapter: &AgentAdapter,
    card: &Value,
    env_model: Option<String>,
) -> String {
    adapter
        .env
        .get("NVIDIA_PARALLEL_MODEL")
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env_model.filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| select_nvidia_model_for_card(card).to_string())
}

fn resolve_nvidia_parallel_model(adapter: &AgentAdapter, card: &Value) -> String {
    resolve_nvidia_parallel_model_with_env(
        adapter,
        card,
        std::env::var("NVIDIA_PARALLEL_MODEL").ok(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    FileOrStdoutJson,
    StdoutJson,
    OutputFileOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentAdapter {
    pub id: String,
    pub program: String,
    pub args: Vec<String>,
    pub timeout_ms: u64,
    pub env: BTreeMap<String, String>,
    pub output_mode: OutputMode,
}

#[derive(Debug, Clone)]
pub struct AdapterExecution {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub elapsed_ms: u64,
    pub output_json: Option<Value>,
    pub blocked_json: Option<Value>,
    pub artifact_bytes: Option<Vec<u8>>,
    pub diagnostic: String,
}

pub fn builtin_adapters() -> BTreeMap<String, AgentAdapter> {
    let mut map = BTreeMap::new();
    map.insert(
        "claude".into(),
        AgentAdapter {
            id: "claude".into(),
            program: "claude".into(),
            args: vec!["-p".into(), "--output-format".into(), "json".into()],
            timeout_ms: 1_800_000,
            env: BTreeMap::new(),
            output_mode: OutputMode::FileOrStdoutJson,
        },
    );
    map.insert(
        "codex".into(),
        AgentAdapter {
            id: "codex".into(),
            program: "codex".into(),
            args: vec!["exec".into()],
            timeout_ms: 1_800_000,
            env: BTreeMap::new(),
            output_mode: OutputMode::FileOrStdoutJson,
        },
    );
    map.insert(
        "gemini".into(),
        AgentAdapter {
            id: "gemini".into(),
            program: "gemini".into(),
            args: vec!["-p".into()],
            timeout_ms: 1_800_000,
            env: BTreeMap::new(),
            output_mode: OutputMode::FileOrStdoutJson,
        },
    );
    let nvp_timeout_ms = std::env::var("ZZZOPS_ADAPTER_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|ms| ms.max(10_000))
        .unwrap_or(900_000);
    map.insert(
        "nvidia-parallel".into(),
        AgentAdapter {
            id: "nvidia-parallel".into(),
            program: "bun".into(),
            args: vec!["run".into()],
            timeout_ms: nvp_timeout_ms,
            env: BTreeMap::new(),
            output_mode: OutputMode::StdoutJson,
        },
    );
    map.insert(
        "opencode".into(),
        AgentAdapter {
            id: "opencode".into(),
            program: "opencode".into(),
            args: vec!["run".into()],
            timeout_ms: 1_800_000,
            env: BTreeMap::new(),
            output_mode: OutputMode::FileOrStdoutJson,
        },
    );
    map.insert(
        "openreview".into(),
        AgentAdapter {
            id: "openreview".into(),
            program: "openreview".into(),
            args: vec!["review".into(), "--dry-run".into()],
            timeout_ms: 600_000,
            env: BTreeMap::new(),
            output_mode: OutputMode::FileOrStdoutJson,
        },
    );
    map.insert(
        "script".into(),
        AgentAdapter {
            id: "script".into(),
            program: "sh".into(),
            args: Vec::new(),
            timeout_ms: 600_000,
            env: BTreeMap::new(),
            output_mode: OutputMode::FileOrStdoutJson,
        },
    );
    map
}

/// Resolves an adapter from `policy["settings"]["factory"]["adapters"]` merged onto built-in defaults.
pub fn resolve_adapter(policy: &Value, requested: Option<&str>) -> Result<AgentAdapter> {
    let mut registry = builtin_adapters();
    if let Some(custom) = policy
        .get("settings")
        .and_then(|s| s.get("factory"))
        .and_then(|f| f.get("adapters"))
        .and_then(Value::as_object)
    {
        for (id, def) in custom {
            let mut base = registry.get(id).cloned().unwrap_or(AgentAdapter {
                id: id.clone(),
                program: id.clone(),
                args: Vec::new(),
                timeout_ms: 1_800_000,
                env: BTreeMap::new(),
                output_mode: OutputMode::FileOrStdoutJson,
            });
            if let Some(p) = def.get("program").and_then(Value::as_str) {
                base.program = p.to_string();
            }
            if let Some(arr) = def.get("args").and_then(Value::as_array) {
                base.args = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
            }
            if let Some(ms) = def.get("timeout_ms").and_then(Value::as_u64) {
                base.timeout_ms = ms.max(100);
            }
            if let Some(env_obj) = def.get("env").and_then(Value::as_object) {
                for (k, v) in env_obj {
                    if let Some(vs) = v.as_str() {
                        base.env.insert(k.clone(), vs.to_string());
                    }
                }
            }
            registry.insert(id.clone(), base);
        }
    }

    let default_id = policy
        .get("settings")
        .and_then(|s| s.get("factory"))
        .and_then(|f| f.get("default_adapter"))
        .and_then(Value::as_str)
        .unwrap_or("claude");

    let target_id = requested.unwrap_or(default_id);
    registry.get(target_id).cloned().ok_or_else(|| {
        Refused::new(
            ErrorCode::NotFound,
            format!("unknown factory agent adapter {target_id:?}"),
        )
    })
}

/// Lists all configured adapters and whether their binary is available on this host.
pub fn list_adapters(policy: &Value) -> Value {
    let mut names: Vec<String> = builtin_adapters().into_keys().collect();
    if let Some(custom) = policy
        .get("settings")
        .and_then(|s| s.get("factory"))
        .and_then(|f| f.get("adapters"))
        .and_then(Value::as_object)
    {
        for k in custom.keys() {
            if !names.contains(k) {
                names.push(k.clone());
            }
        }
    }
    names.sort();

    let items: Vec<Value> = names
        .into_iter()
        .filter_map(|name| {
            let ad = resolve_adapter(policy, Some(&name)).ok()?;
            let available = if ad.id == "script" {
                std::env::var("ZZZOPS_ADAPTER_CMD")
                    .ok()
                    .is_some_and(|s| !s.trim().is_empty())
                    || !ad.args.is_empty()
            } else if ad.id == "nvidia-parallel" {
                discover_external_tool(&ad.program).is_some()
                    && resolve_nvidia_parallel_script(&ad).is_file()
            } else {
                discover_external_tool(&ad.program).is_some()
            };
            Some(json!({
                "id": ad.id,
                "program": ad.program,
                "args": ad.args,
                "timeout_ms": ad.timeout_ms,
                "available": available,
            }))
        })
        .collect();

    json!({
        "ok": true,
        "adapters": items,
    })
}

/// Executes an agent adapter inside `worktree` with task card, output/artifact staging, and cancellation.
pub fn execute_adapter(
    adapter: &AgentAdapter,
    worktree: &Path,
    card: &Value,
    cancel: Arc<AtomicBool>,
) -> Result<AdapterExecution> {
    let stage = TempDir::new().map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed creating adapter staging dir: {e}"),
        )
    })?;
    let card_path = stage.path().join("card.json");
    let out_path = stage.path().join("out.json");
    let blocked_path = stage.path().join("blocked.json");
    let artifact_path = stage.path().join("artifact.md");

    let card_bytes = serde_json::to_vec_pretty(card).map_err(|e| {
        Refused::new(
            ErrorCode::EngineBug,
            format!("failed serializing task card: {e}"),
        )
    })?;
    std::fs::write(&card_path, &card_bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed writing task card: {e}"),
        )
    })?;
    #[cfg(unix)]
    if crate::exec::sandbox_user().is_some() {
        apply_sandbox_stage_permissions(stage.path(), &card_path)?;
    }

    let mut env_pairs: Vec<(String, String)> = adapter
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    env_pairs.push((
        "ZZZOPS_CARD_FILE".into(),
        card_path.to_string_lossy().into(),
    ));
    env_pairs.push(("ZZZOPS_OUT_FILE".into(), out_path.to_string_lossy().into()));
    env_pairs.push((
        "ZZZOPS_BLOCKED_FILE".into(),
        blocked_path.to_string_lossy().into(),
    ));
    env_pairs.push((
        "ZZZOPS_ARTIFACT_FILE".into(),
        artifact_path.to_string_lossy().into(),
    ));
    env_pairs.push((
        "ZZZOPS_GOAL".into(),
        card["goal"].as_u64().unwrap_or(0).to_string(),
    ));
    env_pairs.push((
        "ZZZOPS_NODE".into(),
        card["node"].as_str().unwrap_or("").to_string(),
    ));
    env_pairs.push((
        "ZZZOPS_ATTEMPT".into(),
        card["attempt"].as_u64().unwrap_or(1).to_string(),
    ));
    env_pairs.push((
        "ZZZOPS_HOLDER".into(),
        card["holder"].as_str().unwrap_or("").to_string(),
    ));
    env_pairs.push(("ZZZOPS_WORKTREE".into(), worktree.to_string_lossy().into()));

    let selected_model = resolve_nvidia_parallel_model(adapter, card);
    env_pairs.retain(|(k, _)| k != "NVIDIA_PARALLEL_MODEL");
    env_pairs.push(("NVIDIA_PARALLEL_MODEL".into(), selected_model));

    let opts = BoundedExecOpts {
        cwd: worktree.to_path_buf(),
        env: env_pairs,
        stdin: Some(card_bytes),
        timeout_ms: adapter.timeout_ms,
        cancel: Some(cancel),
        ..Default::default()
    };

    if adapter.id == "nvidia-parallel" {
        return execute_nvidia_parallel_adapter(adapter, &stage, card, opts);
    }

    if adapter.id == "openreview" {
        return execute_openreview_adapter(adapter, card, opts);
    }

    let exec_res = if adapter.id == "script" {
        if let Ok(cmd_str) = std::env::var("ZZZOPS_ADAPTER_CMD") {
            if !cmd_str.trim().is_empty() {
                run_bounded_shell(&cmd_str, &opts)?
            } else {
                let arg_refs: Vec<&str> = adapter.args.iter().map(String::as_str).collect();
                run_bounded_command(&adapter.program, &arg_refs, &opts)?
            }
        } else {
            let arg_refs: Vec<&str> = adapter.args.iter().map(String::as_str).collect();
            run_bounded_command(&adapter.program, &arg_refs, &opts)?
        }
    } else {
        let mut arg_refs: Vec<&str> = adapter.args.iter().map(String::as_str).collect();
        let prompt_arg = card["prompt"].as_str().unwrap_or("");
        if matches!(adapter.id.as_str(), "claude" | "gemini") && !prompt_arg.is_empty() {
            arg_refs.push(prompt_arg);
        }
        run_bounded_command(&adapter.program, &arg_refs, &opts)?
    };

    let blocked_json = if blocked_path.is_file() {
        std::fs::read(&blocked_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    } else {
        None
    };

    let output_json = if out_path.is_file() {
        std::fs::read(&out_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    } else if adapter.output_mode != OutputMode::OutputFileOnly && !exec_res.stdout.is_empty() {
        serde_json::from_slice::<Value>(&exec_res.stdout).ok()
    } else {
        None
    };

    let artifact_bytes = if artifact_path.is_file() {
        std::fs::read(&artifact_path).ok().filter(|b| !b.is_empty())
    } else {
        None
    };

    let diagnostic = if exec_res.timed_out {
        format!(
            "adapter {} timed out after {}ms",
            adapter.id, adapter.timeout_ms
        )
    } else if exec_res.cancelled {
        format!(
            "adapter {} cancelled due to input drift or shutdown",
            adapter.id
        )
    } else if exec_res.exit_code != Some(0) {
        let err_s = String::from_utf8_lossy(&exec_res.stderr);
        let clipped: String = err_s.chars().take(240).collect();
        format!(
            "adapter {} exited with {:?}: {}",
            adapter.id, exec_res.exit_code, clipped
        )
    } else {
        "ok".into()
    };

    Ok(AdapterExecution {
        exit_code: exec_res.exit_code,
        timed_out: exec_res.timed_out,
        cancelled: exec_res.cancelled,
        elapsed_ms: exec_res.elapsed_ms,
        output_json,
        blocked_json,
        artifact_bytes,
        diagnostic,
    })
}

pub fn resolve_nvidia_parallel_script(adapter: &AgentAdapter) -> PathBuf {
    if let Ok(p) = std::env::var("ZZZOPS_NVIDIA_PARALLEL_SCRIPT") {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    if adapter.args.len() >= 2 && adapter.args[0] == "run" {
        return PathBuf::from(&adapter.args[1]);
    }
    if let Ok(home) = std::env::var("HOME") {
        let bin_dir = PathBuf::from(home)
            .join(".gemini")
            .join("config")
            .join("plugins")
            .join("nvidia-parallel")
            .join("bin");
        let agent_script = bin_dir.join("nvp-agent.ts");
        if agent_script.is_file() {
            return agent_script;
        }
        return bin_dir.join("nvp.ts");
    }
    PathBuf::from("nvp-agent.ts")
}

fn extract_json_payload(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        if val.is_object() {
            return Some(val);
        }
    }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            if let Ok(val) = serde_json::from_str::<Value>(rest[..end].trim()) {
                if val.is_object() {
                    return Some(val);
                }
            }
        }
    }
    None
}

fn execute_nvidia_parallel_adapter(
    adapter: &AgentAdapter,
    stage: &TempDir,
    card: &Value,
    opts: BoundedExecOpts,
) -> Result<AdapterExecution> {
    let script_path = resolve_nvidia_parallel_script(adapter);
    if !script_path.is_file() {
        return Err(Refused::new(
            ErrorCode::Environment,
            format!(
                "nvidia-parallel CLI script not found at {}",
                script_path.display()
            ),
        ));
    }

    let is_agent_loop = script_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains("agent"));

    if is_agent_loop {
        let script_s = script_path.to_string_lossy().into_owned();
        let exec_res = run_bounded_command(&adapter.program, &["run", &script_s], &opts)?;
        let out_path = stage.path().join("out.json");
        let artifact_path = stage.path().join("artifact.md");
        let output_json = if out_path.is_file() {
            std::fs::read(&out_path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        } else if !exec_res.stdout.is_empty() {
            serde_json::from_slice::<Value>(&exec_res.stdout).ok()
        } else {
            None
        };
        let artifact_bytes = if artifact_path.is_file() {
            std::fs::read(&artifact_path).ok().filter(|b| !b.is_empty())
        } else {
            None
        };
        let diagnostic = if exec_res.timed_out {
            format!(
                "adapter nvidia-parallel timed out after {}ms",
                adapter.timeout_ms
            )
        } else if exec_res.cancelled {
            "adapter nvidia-parallel cancelled due to input drift or shutdown".into()
        } else if exec_res.exit_code != Some(0) {
            let err_s = String::from_utf8_lossy(&exec_res.stderr);
            let clipped: String = err_s.chars().take(240).collect();
            format!(
                "adapter nvidia-parallel exited with {:?}: {}",
                exec_res.exit_code, clipped
            )
        } else {
            "ok".into()
        };
        return Ok(AdapterExecution {
            exit_code: exec_res.exit_code,
            timed_out: exec_res.timed_out,
            cancelled: exec_res.cancelled,
            elapsed_ms: exec_res.elapsed_ms,
            output_json,
            blocked_json: None,
            artifact_bytes,
            diagnostic,
        });
    }

    let task_id = format!(
        "g{}-{}-a{}",
        card["goal"].as_u64().unwrap_or(0),
        card["node"].as_str().unwrap_or("node"),
        card["attempt"].as_u64().unwrap_or(1)
    );
    let model = resolve_nvidia_parallel_model(adapter, card);
    let fallback_model = adapter
        .env
        .get("NVIDIA_PARALLEL_FALLBACK_MODEL")
        .cloned()
        .or_else(|| std::env::var("NVIDIA_PARALLEL_FALLBACK_MODEL").ok())
        .filter(|s| !s.trim().is_empty());
    let max_tokens = adapter
        .env
        .get("NVIDIA_PARALLEL_MAX_TOKENS")
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| {
            std::env::var("NVIDIA_PARALLEL_MAX_TOKENS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
        })
        .unwrap_or(DEFAULT_NVIDIA_PARALLEL_MAX_TOKENS)
        .max(DEFAULT_NVIDIA_PARALLEL_MAX_TOKENS);

    let prompt = card["prompt"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .unwrap_or_else(|| serde_json::to_string_pretty(card).unwrap_or_default());

    let mut spec = json!({
        "tasks": [{
            "id": task_id,
            "prompt": prompt,
            "system": "You are a zzzzops autonomous worker executing a task card. Return a concise JSON object with your result.",
            "model": model,
            "maxTokens": max_tokens,
        }],
        "concurrency": 1,
        "defaultModel": model,
        "waitMs": adapter.timeout_ms.saturating_sub(5_000).max(30_000),
    });
    if let Some(fb) = fallback_model {
        spec["fallbackModel"] = json!(fb);
    }

    let tasks_path = stage.path().join("nvp_tasks.json");
    let spec_bytes = serde_json::to_vec_pretty(&spec).map_err(|e| {
        Refused::new(
            ErrorCode::EngineBug,
            format!("failed serializing nvidia-parallel dispatch spec: {e}"),
        )
    })?;
    std::fs::write(&tasks_path, &spec_bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed writing nvidia-parallel dispatch spec: {e}"),
        )
    })?;

    let script_s = script_path.to_string_lossy().into_owned();
    let tasks_s = tasks_path.to_string_lossy().into_owned();
    let exec_res = run_bounded_command(
        &adapter.program,
        &["run", &script_s, "dispatch", &tasks_s],
        &opts,
    )?;

    if exec_res.timed_out || exec_res.cancelled || exec_res.exit_code != Some(0) {
        let diagnostic = if exec_res.timed_out {
            format!(
                "adapter nvidia-parallel timed out after {}ms",
                adapter.timeout_ms
            )
        } else if exec_res.cancelled {
            "adapter nvidia-parallel cancelled due to input drift or shutdown".into()
        } else {
            let err_s = String::from_utf8_lossy(&exec_res.stderr);
            let clipped: String = err_s.chars().take(240).collect();
            format!(
                "adapter nvidia-parallel exited with {:?}: {}",
                exec_res.exit_code, clipped
            )
        };
        return Ok(AdapterExecution {
            exit_code: exec_res.exit_code,
            timed_out: exec_res.timed_out,
            cancelled: exec_res.cancelled,
            elapsed_ms: exec_res.elapsed_ms,
            output_json: None,
            blocked_json: None,
            artifact_bytes: None,
            diagnostic,
        });
    }

    let batch: Value = serde_json::from_slice(&exec_res.stdout).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("nvidia-parallel returned non-JSON batch output: {e}"),
        )
    })?;

    let task = batch
        .get("tasks")
        .and_then(|t| t.get(&task_id))
        .ok_or_else(|| {
            Refused::new(
                ErrorCode::Environment,
                format!("nvidia-parallel batch missing task {task_id:?}"),
            )
        })?;

    let status = task["status"].as_str().unwrap_or("failed");
    if status != "succeeded" {
        let err_msg = task["lastError"]
            .as_str()
            .unwrap_or("nvidia-parallel task did not succeed");
        return Ok(AdapterExecution {
            exit_code: Some(1),
            timed_out: false,
            cancelled: false,
            elapsed_ms: exec_res.elapsed_ms,
            output_json: None,
            blocked_json: None,
            artifact_bytes: None,
            diagnostic: format!("nvidia-parallel task {task_id} {status}: {err_msg}"),
        });
    }

    let raw_output = task["output"].as_str().unwrap_or("");
    let output_json = extract_json_payload(raw_output).unwrap_or_else(|| {
        json!({
            "summary": raw_output,
            "model": task["model"],
            "used_fallback": task["usedFallback"],
            "batch_id": batch["batchId"],
        })
    });
    let artifact_bytes = if raw_output.is_empty() {
        None
    } else {
        Some(raw_output.as_bytes().to_vec())
    };

    Ok(AdapterExecution {
        exit_code: Some(0),
        timed_out: false,
        cancelled: false,
        elapsed_ms: exec_res.elapsed_ms,
        output_json: Some(output_json),
        blocked_json: None,
        artifact_bytes,
        diagnostic: "ok".into(),
    })
}

fn execute_openreview_adapter(
    adapter: &AgentAdapter,
    card: &Value,
    opts: BoundedExecOpts,
) -> Result<AdapterExecution> {
    let repo = adapter
        .env
        .get("OPENREVIEW_REPO")
        .cloned()
        .or_else(|| card["repo"].as_str().map(String::from))
        .or_else(|| std::env::var("OPENREVIEW_REPO").ok())
        .filter(|s| !s.trim().is_empty());
    let pr = adapter
        .env
        .get("OPENREVIEW_PR")
        .cloned()
        .or_else(|| card["pr"].as_u64().map(|n| n.to_string()))
        .or_else(|| card["pr"].as_str().map(String::from))
        .or_else(|| std::env::var("OPENREVIEW_PR").ok())
        .filter(|s| !s.trim().is_empty());
    let branch = adapter
        .env
        .get("OPENREVIEW_BRANCH")
        .cloned()
        .or_else(|| card["branch"].as_str().map(String::from))
        .or_else(|| std::env::var("OPENREVIEW_BRANCH").ok())
        .filter(|s| !s.trim().is_empty());
    let apply_mode = std::env::var("OPENREVIEW_APPLY")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let (mode, owned_args): (&str, Vec<String>) = match (repo, pr) {
        (Some(r), Some(p)) => {
            let mut a = vec!["review".into(), "--repo".into(), r, "--pr".into(), p];
            if let Some(b) = branch {
                a.push("--branch".into());
                a.push(b);
            }
            if !apply_mode {
                a.push("--dry-run".into());
            }
            ("review", a)
        }
        _ => ("verify-config", vec!["verify-config".into()]),
    };

    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let exec_res = run_bounded_command(&adapter.program, &arg_refs, &opts)?;

    let stdout_s = String::from_utf8_lossy(&exec_res.stdout).into_owned();
    let stderr_s = String::from_utf8_lossy(&exec_res.stderr).into_owned();
    let blocker_count = stdout_s
        .lines()
        .filter(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("[blocker]") || low.contains("blocker:")
        })
        .count();

    let output_json = serde_json::from_str::<Value>(stdout_s.trim())
        .ok()
        .or_else(|| {
            Some(json!({
                "adapter": "openreview",
                "mode": mode,
                "blocker_count": blocker_count,
                "summary": stdout_s.chars().take(4000).collect::<String>(),
            }))
        });
    let artifact_bytes = if stdout_s.is_empty() {
        None
    } else {
        Some(stdout_s.into_bytes())
    };
    let diagnostic = if exec_res.timed_out {
        format!(
            "adapter openreview timed out after {}ms",
            adapter.timeout_ms
        )
    } else if exec_res.cancelled {
        "adapter openreview cancelled due to input drift or shutdown".into()
    } else if exec_res.exit_code != Some(0) {
        let clipped: String = stderr_s.chars().take(240).collect();
        format!(
            "adapter openreview ({mode}) exited with {:?}: {}",
            exec_res.exit_code, clipped
        )
    } else {
        "ok".into()
    };

    Ok(AdapterExecution {
        exit_code: exec_res.exit_code,
        timed_out: exec_res.timed_out,
        cancelled: exec_res.cancelled,
        elapsed_ms: exec_res.elapsed_ms,
        output_json,
        blocked_json: None,
        artifact_bytes,
        diagnostic,
    })
}

#[cfg(unix)]
fn apply_sandbox_stage_permissions(stage_dir: &Path, card_path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(stage_dir, std::fs::Permissions::from_mode(0o777)).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed setting sandbox staging dir permissions: {e}"),
        )
    })?;
    std::fs::set_permissions(card_path, std::fs::Permissions::from_mode(0o644)).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed setting sandbox card permissions: {e}"),
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_adapters_includes_nvidia_parallel() {
        let adapters = builtin_adapters();
        let nvp = adapters
            .get("nvidia-parallel")
            .expect("nvidia-parallel adapter must be registered");
        assert_eq!(nvp.program, "bun");
        assert_eq!(nvp.output_mode, OutputMode::StdoutJson);
    }

    #[test]
    fn extract_json_payload_handles_raw_and_fenced() {
        let raw = r#"{"status":"done","files":["a.rs"]}"#;
        let parsed = extract_json_payload(raw).expect("raw json");
        assert_eq!(parsed["status"], "done");

        let fenced = "Here is the result:\n```json\n{\"ok\":true}\n```\n";
        let parsed_fenced = extract_json_payload(fenced).expect("fenced json");
        assert_eq!(parsed_fenced["ok"], true);

        assert!(extract_json_payload("plain text summary").is_none());
    }

    #[test]
    fn nvidia_parallel_adapter_executes_with_hermetic_script() {
        if discover_external_tool("bun").is_none() {
            return;
        }
        let dir = TempDir::new().unwrap();
        let fake_nvp = dir.path().join("fake_nvp.ts");
        std::fs::write(
            &fake_nvp,
            r#"
import { readFileSync } from "node:fs";
const spec = JSON.parse(readFileSync(process.argv[3], "utf8"));
const t = spec.tasks[0];
console.log(JSON.stringify({
  batchId: "batch-test-1",
  tasks: {
    [t.id]: {
      id: t.id,
      model: t.model,
      usedFallback: false,
      status: "succeeded",
      attempts: 1,
      output: JSON.stringify({ result: "verified", maxTokens: t.maxTokens })
    }
  }
}));
"#,
        )
        .unwrap();

        let mut adapter = builtin_adapters().remove("nvidia-parallel").unwrap();
        adapter.args = vec!["run".into(), fake_nvp.to_string_lossy().into_owned()];
        let card = json!({
            "goal": 7,
            "node": "impl",
            "attempt": 1,
            "holder": "worker-1",
            "prompt": "Implement feature X"
        });
        let exec = execute_adapter(
            &adapter,
            dir.path(),
            &card,
            Arc::new(AtomicBool::new(false)),
        )
        .expect("adapter execution");
        assert_eq!(exec.exit_code, Some(0));
        assert_eq!(exec.diagnostic, "ok");
        let out = exec.output_json.expect("output json");
        assert_eq!(out["result"], "verified");
        assert_eq!(out["maxTokens"], 8192);
    }

    #[test]
    fn resolve_nvidia_parallel_model_ignores_blank_adapter_override() {
        let mut adapter = builtin_adapters().remove("nvidia-parallel").unwrap();
        adapter
            .env
            .insert("NVIDIA_PARALLEL_MODEL".into(), "   ".into());

        let arch_card = json!({"capability": "architectural"});
        let impl_card = json!({"capability": "implementation"});

        assert_eq!(
            resolve_nvidia_parallel_model_with_env(&adapter, &arch_card, None),
            ULTRA_NVIDIA_PARALLEL_MODEL
        );
        assert_eq!(
            resolve_nvidia_parallel_model_with_env(&adapter, &impl_card, Some("  ".into())),
            DEFAULT_NVIDIA_PARALLEL_MODEL
        );
        assert_eq!(
            resolve_nvidia_parallel_model_with_env(
                &adapter,
                &impl_card,
                Some("custom/model-from-env".into())
            ),
            "custom/model-from-env"
        );

        adapter.env.insert(
            "NVIDIA_PARALLEL_MODEL".into(),
            "custom/adapter-model".into(),
        );
        assert_eq!(
            resolve_nvidia_parallel_model_with_env(
                &adapter,
                &impl_card,
                Some("custom/model-from-env".into())
            ),
            "custom/adapter-model"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sandbox_stage_permissions_allow_sandbox_user_rw() {
        use std::os::unix::fs::PermissionsExt;
        let stage = TempDir::new().unwrap();
        let card_path = stage.path().join("card.json");
        std::fs::write(&card_path, b"{}").unwrap();
        std::fs::set_permissions(&card_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        apply_sandbox_stage_permissions(stage.path(), &card_path).unwrap();

        let dir_mode = std::fs::metadata(stage.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let card_mode = std::fs::metadata(&card_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o777);
        assert_eq!(card_mode, 0o644);
    }
}
