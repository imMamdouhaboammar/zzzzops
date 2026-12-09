//! Built-in stdio JSON-RPC 2.0 MCP server (`zzzzops mcp`) exposing 15 Software Factory tools.

use crate::cli::{
    bootstrap::{run as run_bootstrap, BootstrapArgs},
    decisions::{run_answer, AnswerArgs},
    doctor::{run as run_doctor, DoctorArgs},
    factory::{run as run_factory, FactoryArgs, FactoryCmd, FactoryTickArgs},
    lifecycle::{
        run_abandon, run_new, run_renew, run_start, run_submit, AbandonArgs, NewArgs, RenewArgs,
        StartArgs, SubmitArgs,
    },
    memory::{
        run as run_memory, MemoryAddArgs, MemoryArgs, MemoryCmd, MemoryListArgs, MemorySearchArgs,
    },
    quality::{run_attest, run_scan, AttestArgs, QualityScanArgs},
    read::{run_next, run_show, run_validate, NextArgs, ShowArgs, ValidateArgs},
    CliOutput, GlobalOpts,
};
use crate::error::{ErrorCode, Refused, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use tempfile::NamedTempFile;

/// Serves JSON-RPC 2.0 MCP messages line-by-line over stdin/stdout until EOF.
pub fn serve_stdio(global: &GlobalOpts) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let line = line_res
            .map_err(|e| Refused::new(ErrorCode::Environment, format!("stdin read failed: {e}")))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32700, "message": format!("Parse error: {e}")}
                });
                writeln!(out, "{resp}").ok();
                out.flush().ok();
                continue;
            }
        };
        if let Some(resp) = handle_request(global, &req) {
            writeln!(out, "{resp}").map_err(|e| {
                Refused::new(ErrorCode::Environment, format!("stdout write failed: {e}"))
            })?;
            out.flush().ok();
        }
    }
    Ok(())
}

pub fn handle_request(global: &GlobalOpts, req: &Value) -> Option<Value> {
    let id = req.get("id")?.clone();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "zzzzops", "version": env!("CARGO_PKG_VERSION")},
        })),
        "tools/list" => Ok(json!({ "tools": tool_catalog() })),
        "tools/call" => dispatch_tool_call(global, &params),
        _ => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("Method not found: {method}")}
            }))
        }
    };

    match result {
        Ok(res) => Some(json!({"jsonrpc": "2.0", "id": id, "result": res})),
        Err(err) => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "isError": true,
                "content": [{"type": "text", "text": err.envelope(None).to_string()}]
            }
        })),
    }
}

fn tool_catalog() -> Value {
    json!([
        {
            "name": "zzzzops_bootstrap",
            "description": "Initialize .zzzops/ policy, workflow, and prompts in a repository.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string"},
                    "commit": {"type": "boolean"},
                    "force": {"type": "boolean"}
                }
            }
        },
        {
            "name": "zzzzops_next",
            "description": "Return eligible workflow actions, human items, waiting nodes, and running leases.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string"},
                    "all": {"type": "boolean"}
                }
            }
        },
        {
            "name": "zzzzops_show",
            "description": "Inspect one goal document and node frontier states.",
            "inputSchema": {
                "type": "object",
                "required": ["goal"],
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "node": {"type": "string"}
                }
            }
        },
        {
            "name": "zzzzops_validate",
            "description": "Validate repository policy, workflow DAG, and goal documents.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string"},
                    "policy": {"type": "boolean"}
                }
            }
        },
        {
            "name": "zzzzops_new",
            "description": "Create a durable Git-native goal from title and spec.",
            "inputSchema": {
                "type": "object",
                "required": ["title", "spec"],
                "properties": {
                    "repo": {"type": "string"},
                    "title": {"type": "string"},
                    "spec": {"type": "string"},
                    "priority": {"type": "integer"},
                    "depends_on": {"type": "array", "items": {"type": "integer"}},
                    "request_key": {"type": "string"}
                }
            }
        },
        {
            "name": "zzzzops_start",
            "description": "Claim a workflow node lease or run a deterministic op node.",
            "inputSchema": {
                "type": "object",
                "required": ["goal", "node", "holder"],
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "node": {"type": "string"},
                    "holder": {"type": "string"},
                    "reclaim": {"type": "boolean"},
                    "force": {"type": "boolean"}
                }
            }
        },
        {
            "name": "zzzzops_submit",
            "description": "Submit agent node output JSON (or blocked payload) and optional markdown artifact.",
            "inputSchema": {
                "type": "object",
                "required": ["goal", "node", "attempt", "holder"],
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "node": {"type": "string"},
                    "attempt": {"type": "integer"},
                    "holder": {"type": "string"},
                    "output": {"type": "object"},
                    "blocked": {"type": "object"},
                    "artifact_markdown": {"type": "string"}
                }
            }
        },
        {
            "name": "zzzzops_renew",
            "description": "Renew an active worker lease and check for input drift.",
            "inputSchema": {
                "type": "object",
                "required": ["goal", "node", "attempt"],
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "node": {"type": "string"},
                    "attempt": {"type": "integer"}
                }
            }
        },
        {
            "name": "zzzzops_abandon",
            "description": "Abandon an active lease so the node can be reclaimed.",
            "inputSchema": {
                "type": "object",
                "required": ["goal", "node", "attempt"],
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "node": {"type": "string"},
                    "attempt": {"type": "integer"},
                    "force": {"type": "boolean"},
                    "note": {"type": "string"}
                }
            }
        },
        {
            "name": "zzzzops_answer",
            "description": "Record a fenced human decision or approval.",
            "inputSchema": {
                "type": "object",
                "required": ["goal", "node", "fp", "answer"],
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "node": {"type": "string"},
                    "fp": {"type": "string"},
                    "answer": {"type": "object"}
                }
            }
        },
        {
            "name": "zzzzops_quality_scan",
            "description": "Run QualityLayer changed-file scanners (secrets, dependencies, workflows, code, health).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "base": {"type": "string"}
                }
            }
        },
        {
            "name": "zzzzops_attest",
            "description": "Record a human attestation on a user-classified Done-means point.",
            "inputSchema": {
                "type": "object",
                "required": ["goal", "point", "text"],
                "properties": {
                    "repo": {"type": "string"},
                    "goal": {"type": "string"},
                    "point": {"type": "string"},
                    "text": {"type": "string"},
                    "by": {"type": "string"},
                    "evidence": {"type": "string"}
                }
            }
        },
        {
            "name": "zzzzops_memory",
            "description": "Add, search, or list local persistent project memories.",
            "inputSchema": {
                "type": "object",
                "required": ["action"],
                "properties": {
                    "repo": {"type": "string"},
                    "action": {"type": "string", "enum": ["add", "search", "list"]},
                    "kind": {"type": "string"},
                    "title": {"type": "string"},
                    "body": {"type": "string"},
                    "query": {"type": "string"},
                    "tags": {"type": "array", "items": {"type": "string"}},
                    "paths": {"type": "array", "items": {"type": "string"}},
                    "limit": {"type": "integer"}
                }
            }
        },
        {
            "name": "zzzzops_doctor",
            "description": "Inspect Git, policy, worktrees, leases, QualityLayer scanners, and stability state.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string"}
                }
            }
        },
        {
            "name": "zzzzops_factory_tick",
            "description": "Run one bounded autonomous Software Factory dispatch tick.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string"},
                    "max_workers": {"type": "integer"},
                    "dry_run": {"type": "boolean"},
                    "ops_only": {"type": "boolean"},
                    "adapter": {"type": "string"}
                }
            }
        }
    ])
}

fn dispatch_tool_call(global: &GlobalOpts, params: &Value) -> Result<Value> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| Refused::new(ErrorCode::Usage, "tools/call missing tool name"))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let mut opts = global.clone();
    if let Some(repo) = args.get("repo").and_then(Value::as_str) {
        opts.repo = Some(PathBuf::from(repo));
    }
    opts.json = true;

    let payload = match name {
        "zzzzops_bootstrap" => run_bootstrap(
            &opts,
            BootstrapArgs {
                dir: opts.repo.clone(),
                dry_run: false,
                force: args.get("force").and_then(Value::as_bool).unwrap_or(false),
                commit: args.get("commit").and_then(Value::as_bool).unwrap_or(false),
            },
        )?,
        "zzzzops_next" => run_next(
            &opts,
            NextArgs {
                goals: Vec::new(),
                all: args.get("all").and_then(Value::as_bool).unwrap_or(false),
            },
        )?,
        "zzzzops_show" => {
            let goal = req_str(&args, "goal")?;
            let node = args.get("node").and_then(Value::as_str).map(String::from);
            match run_show(&opts, ShowArgs { goal, node })? {
                CliOutput::Json(v) | CliOutput::JsonExit(v, _) => v,
                CliOutput::Text(t) => json!({"text": t}),
                CliOutput::Silent => json!({}),
            }
        }
        "zzzzops_validate" => run_validate(
            &opts,
            ValidateArgs {
                goals: Vec::new(),
                policy: args.get("policy").and_then(Value::as_bool).unwrap_or(true),
                dir: None,
            },
        )?,
        "zzzzops_new" => {
            let title = req_str(&args, "title")?;
            let spec = req_str(&args, "spec")?;
            let mut body = json!({"title": title, "spec": spec});
            if let Some(p) = args.get("priority").and_then(Value::as_i64) {
                body["priority"] = json!(p);
            }
            if let Some(deps) = args.get("depends_on") {
                body["depends_on"] = deps.clone();
            }
            if let Some(rk) = args.get("request_key") {
                body["request_key"] = rk.clone();
            }
            let tmp = write_temp_bytes(body.to_string().as_bytes())?;
            run_new(
                &opts,
                NewArgs {
                    file: tmp.path().to_path_buf(),
                },
            )?
        }
        "zzzzops_start" => run_start(
            &opts,
            StartArgs {
                goal: req_str(&args, "goal")?,
                node: req_str(&args, "node")?,
                holder: req_str(&args, "holder")?,
                reclaim: args
                    .get("reclaim")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                force: args.get("force").and_then(Value::as_bool).unwrap_or(false),
            },
        )?,
        "zzzzops_submit" => {
            let goal = req_str(&args, "goal")?;
            let node = req_str(&args, "node")?;
            let attempt = args
                .get("attempt")
                .and_then(Value::as_u64)
                .ok_or_else(|| Refused::new(ErrorCode::Usage, "attempt is required"))?;
            let holder = req_str(&args, "holder")?;

            let mut out_tmp = None;
            let mut blk_tmp = None;
            let mut art_tmp = None;

            if let Some(out_val) = args.get("output") {
                out_tmp = Some(write_temp_bytes(out_val.to_string().as_bytes())?);
            }
            if let Some(blk_val) = args.get("blocked") {
                blk_tmp = Some(write_temp_bytes(blk_val.to_string().as_bytes())?);
            }
            if let Some(art_md) = args.get("artifact_markdown").and_then(Value::as_str) {
                art_tmp = Some(write_temp_bytes(art_md.as_bytes())?);
            }

            run_submit(
                &opts,
                SubmitArgs {
                    goal,
                    node,
                    attempt,
                    holder,
                    output: out_tmp.as_ref().map(|t| t.path().to_path_buf()),
                    blocked: blk_tmp.as_ref().map(|t| t.path().to_path_buf()),
                    artifact: art_tmp.as_ref().map(|t| t.path().to_path_buf()),
                },
            )?
        }
        "zzzzops_renew" => run_renew(
            &opts,
            RenewArgs {
                goal: req_str(&args, "goal")?,
                node: req_str(&args, "node")?,
                attempt: args
                    .get("attempt")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| Refused::new(ErrorCode::Usage, "attempt is required"))?,
            },
        )?,
        "zzzzops_abandon" => run_abandon(
            &opts,
            AbandonArgs {
                goal: req_str(&args, "goal")?,
                node: req_str(&args, "node")?,
                attempt: args
                    .get("attempt")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| Refused::new(ErrorCode::Usage, "attempt is required"))?,
                force: args.get("force").and_then(Value::as_bool).unwrap_or(false),
                note: args.get("note").and_then(Value::as_str).map(String::from),
            },
        )?,
        "zzzzops_answer" => {
            let answer_val = args
                .get("answer")
                .ok_or_else(|| Refused::new(ErrorCode::Usage, "answer object is required"))?;
            let tmp = write_temp_bytes(answer_val.to_string().as_bytes())?;
            run_answer(
                &opts,
                AnswerArgs {
                    goal: req_str(&args, "goal")?,
                    node: req_str(&args, "node")?,
                    fp: req_str(&args, "fp")?,
                    file: tmp.path().to_path_buf(),
                },
            )?
        }
        "zzzzops_quality_scan" => run_scan(
            &opts,
            QualityScanArgs {
                goal: args.get("goal").and_then(Value::as_str).map(String::from),
                base: args.get("base").and_then(Value::as_str).map(String::from),
            },
        )?,
        "zzzzops_attest" => run_attest(
            &opts,
            AttestArgs {
                goal: req_str(&args, "goal")?,
                point: req_str(&args, "point")?,
                text: req_str(&args, "text")?,
                by: args
                    .get("by")
                    .and_then(Value::as_str)
                    .unwrap_or("you")
                    .to_string(),
                evidence: args
                    .get("evidence")
                    .and_then(Value::as_str)
                    .map(String::from),
            },
        )?,
        "zzzzops_memory" => dispatch_memory_tool(&opts, &args)?,
        "zzzzops_doctor" => run_doctor(&opts, DoctorArgs {})?,
        "zzzzops_factory_tick" => run_factory(
            &opts,
            FactoryArgs {
                cmd: FactoryCmd::Tick(FactoryTickArgs {
                    max_workers: args
                        .get("max_workers")
                        .and_then(Value::as_u64)
                        .map(|v| v as usize),
                    dry_run: args
                        .get("dry_run")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    ops_only: args
                        .get("ops_only")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    adapter: args
                        .get("adapter")
                        .and_then(Value::as_str)
                        .map(String::from),
                    holder_prefix: "factory".into(),
                }),
            },
        )?,
        _ => {
            return Err(Refused::new(
                ErrorCode::Usage,
                format!("unknown MCP tool: {name:?}"),
            ))
        }
    };

    Ok(json!({
        "content": [{"type": "text", "text": payload.to_string()}]
    }))
}

fn dispatch_memory_tool(opts: &GlobalOpts, args: &Value) -> Result<Value> {
    let action = req_str(args, "action")?;
    let tags = str_array(args, "tags");
    let paths = str_array(args, "paths");
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
    let cmd = match action.as_str() {
        "add" => MemoryCmd::Add(MemoryAddArgs {
            kind: args
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("lesson")
                .to_string(),
            title: req_str(args, "title")?,
            body: req_str(args, "body")?,
            tags,
            paths,
            goal: args.get("goal").and_then(Value::as_str).map(String::from),
            node: args.get("node").and_then(Value::as_str).map(String::from),
        }),
        "search" => MemoryCmd::Search(MemorySearchArgs {
            query: req_str(args, "query")?,
            paths,
            limit,
        }),
        "list" => MemoryCmd::List(MemoryListArgs {
            kind: args.get("kind").and_then(Value::as_str).map(String::from),
            limit,
        }),
        other => {
            return Err(Refused::new(
                ErrorCode::Usage,
                format!("unsupported memory action {other:?}"),
            ))
        }
    };
    run_memory(opts, MemoryArgs { cmd })
}

fn req_str(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| Refused::new(ErrorCode::Usage, format!("{key} is required")))
}

fn str_array(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn write_temp_bytes(bytes: &[u8]) -> Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new().map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed creating temporary MCP file: {e}"),
        )
    })?;
    tmp.write_all(bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed writing temporary MCP file: {e}"),
        )
    })?;
    Ok(tmp)
}
