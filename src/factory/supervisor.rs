//! Autonomous Software Factory supervisor: parallel dispatch, lease heartbeats, drift cancellation, and watchdog telemetry.

use crate::canon::read_now;
use crate::cli::lifecycle::{
    run_abandon, run_renew, run_start, run_submit, AbandonArgs, RenewArgs, StartArgs, SubmitArgs,
};
use crate::cli::{eval_portfolio, load_repo_and_graphs, GlobalOpts};
use crate::engine::stability::check_mass_expiry;
use crate::error::{ErrorCode, Refused, Result};
use crate::factory::agents::{execute_adapter, resolve_adapter, AgentAdapter};
use crate::fs_lock::FileLock;
use crate::git::atomic_write;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::NamedTempFile;

static SIGNAL_SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct FactoryOpts {
    pub max_workers: Option<usize>,
    pub interval_ms: u64,
    pub once: bool,
    pub dry_run: bool,
    pub ops_only: bool,
    pub adapter: Option<String>,
    pub holder_prefix: String,
    pub max_cycles: Option<u64>,
    pub stop_when_idle: bool,
    pub goal_filter: Option<std::collections::BTreeSet<u64>>,
    pub exclude_nodes: Vec<String>,
}

impl Default for FactoryOpts {
    fn default() -> Self {
        Self {
            max_workers: None,
            interval_ms: 2_000,
            once: false,
            dry_run: false,
            ops_only: false,
            adapter: None,
            holder_prefix: "factory".into(),
            max_cycles: None,
            stop_when_idle: false,
            goal_filter: None,
            exclude_nodes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DispatchAction {
    goal: u64,
    node: String,
    kind: String,
    reason: String,
}

#[derive(Debug, Clone)]
struct ClaimedWorker {
    goal: u64,
    node: String,
    attempt: u64,
    holder: String,
    worktree: PathBuf,
    card: Value,
    adapter: AgentAdapter,
}

pub fn heartbeat_path(repo_root: &Path) -> PathBuf {
    repo_root
        .join(".zzzops")
        .join("runtime")
        .join("factory-heartbeat.json")
}

pub fn events_path(repo_root: &Path) -> PathBuf {
    repo_root
        .join(".zzzops")
        .join("runtime")
        .join("events.jsonl")
}

/// Runs one deterministic factory dispatch tick.
pub fn run_tick(
    g: &GlobalOpts,
    opts: &FactoryOpts,
    cycle: u64,
    shutdown: &Arc<AtomicBool>,
) -> Result<Value> {
    let (git, state, graphs) = load_repo_and_graphs(g, true)?;
    let now = read_now()?;
    let portfolio = eval_portfolio(&state, &graphs, opts.goal_filter.as_ref())?;

    if let Some(mass) = check_mass_expiry(&state.policy, &state, now) {
        let report = json!({
            "ok": false,
            "cycle": cycle,
            "mass_expiry": true,
            "details": mass,
            "dispatched": 0,
            "succeeded": 0,
            "failed": 0,
            "needs_human": portfolio.needs_human.len(),
            "waiting": portfolio.waiting.len(),
            "running": portfolio.running.len(),
        });
        write_heartbeat(&git.repo_root, &report, now)?;
        append_event(
            &git.repo_root,
            &json!({"cycle": cycle, "event": "mass_expiry", "ts": now, "details": mass}),
        );
        return Err(Refused::new(
            ErrorCode::MassExpiry,
            "mass lease expiry detected; factory supervisor paused",
        )
        .with_details(mass));
    }

    let policy_max = state.policy["settings"]["parallelism"]["max_workers"]
        .as_u64()
        .unwrap_or(10) as usize;
    let cap = opts.max_workers.unwrap_or(policy_max).max(1);
    let active_leases = state.leases.values().filter(|l| !l.is_expired(now)).count();
    let slots = cap.saturating_sub(active_leases);

    let mut candidates: Vec<DispatchAction> = portfolio
        .actions
        .iter()
        .filter_map(|a| {
            let goal = a.get("goal").and_then(Value::as_u64)?;
            let node = a.get("node").and_then(Value::as_str)?.to_string();
            let kind = a
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("agent")
                .to_string();
            let reason = a
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("new")
                .to_string();
            if opts.ops_only && kind != "op" {
                return None;
            }
            if opts.exclude_nodes.iter().any(|ex| ex == &node) {
                return None;
            }
            Some(DispatchAction {
                goal,
                node,
                kind,
                reason,
            })
        })
        .collect();

    // Prioritize deterministic `op` nodes before `agent` nodes.
    candidates.sort_by_key(|c| if c.kind == "op" { 0_u8 } else { 1_u8 });
    candidates.truncate(slots);

    if opts.dry_run {
        return Ok(json!({
            "ok": true,
            "dry_run": true,
            "cycle": cycle,
            "slots": slots,
            "planned": candidates,
            "needs_human": portfolio.needs_human.len(),
            "waiting": portfolio.waiting.len(),
            "running": portfolio.running.len(),
        }));
    }

    let mut op_actions = Vec::new();
    let mut claimed_agents = Vec::new();
    let mut claim_errors = Vec::new();

    for (idx, action) in candidates.iter().enumerate() {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        if action.kind == "op" {
            op_actions.push((idx, action.clone()));
            continue;
        }

        let adapter = match resolve_adapter(&state.policy, opts.adapter.as_deref()) {
            Ok(ad) => ad,
            Err(e) => {
                claim_errors.push(json!({
                    "goal": action.goal,
                    "node": action.node,
                    "error": e.message,
                }));
                continue;
            }
        };

        let holder = format!("{}:{}-c{}-{}", opts.holder_prefix, action.node, cycle, idx);
        let has_expired_lease = state
            .leases
            .get(&(action.goal, action.node.clone()))
            .is_some_and(|l| l.is_expired(now));
        let start_res = run_start(
            g,
            StartArgs {
                goal: action.goal.to_string(),
                node: action.node.clone(),
                holder: holder.clone(),
                reclaim: action.reason == "reclaim" || has_expired_lease,
                force: false,
            },
        );
        match start_res {
            Ok(card) => {
                let attempt = card["attempt"].as_u64().unwrap_or(1);
                let wt = card["worktree"]
                    .as_str()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| git.repo_root.clone());
                claimed_agents.push(ClaimedWorker {
                    goal: action.goal,
                    node: action.node.clone(),
                    attempt,
                    holder,
                    worktree: wt,
                    card,
                    adapter,
                });
            }
            Err(e) => {
                claim_errors.push(json!({
                    "goal": action.goal,
                    "node": action.node,
                    "code": e.code.as_str(),
                    "error": e.message,
                }));
            }
        }
    }

    let ttl_secs = state.policy["settings"]["leases"]["ttl_minutes"]
        .as_u64()
        .unwrap_or(120)
        * 60;
    let hb_cfg_secs = state.policy["settings"]["factory"]["heartbeat_interval_secs"]
        .as_u64()
        .unwrap_or(300);
    let renew_every_secs = hb_cfg_secs.min((ttl_secs / 3).max(1)).max(1);

    let git_cas_mutex = Mutex::new(());
    let mut outcomes = Vec::new();
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    let (op_results, agent_results) = std::thread::scope(|scope| {
        let op_handles: Vec<_> = op_actions
            .iter()
            .map(|(idx, act)| {
                let holder = format!("{}:op-c{}-{}", opts.holder_prefix, cycle, idx);
                let cas_lock = &git_cas_mutex;
                let has_expired_lease = state
                    .leases
                    .get(&(act.goal, act.node.clone()))
                    .is_some_and(|l| l.is_expired(now));
                scope.spawn(move || {
                    let _guard = cas_lock.lock().unwrap();
                    let res = run_start(
                        g,
                        StartArgs {
                            goal: act.goal.to_string(),
                            node: act.node.clone(),
                            holder,
                            reclaim: act.reason == "reclaim" || has_expired_lease,
                            force: false,
                        },
                    );
                    (act.clone(), res)
                })
            })
            .collect();

        let agent_handles: Vec<_> = claimed_agents
            .iter()
            .map(|worker| {
                let cas_lock = &git_cas_mutex;
                let sd = Arc::clone(shutdown);
                scope.spawn(move || {
                    run_single_agent_worker(g, worker, renew_every_secs, cas_lock, &sd)
                })
            })
            .collect();

        let ops_done: Vec<_> = op_handles
            .into_iter()
            .map(|h| h.join().expect("op worker panicked"))
            .collect();
        let agents_done: Vec<_> = agent_handles
            .into_iter()
            .map(|h| h.join().expect("agent worker panicked"))
            .collect();
        (ops_done, agents_done)
    });

    for (act, res) in op_results {
        match res {
            Ok(v) => {
                let op_ok = v.get("op_ok").and_then(Value::as_bool).unwrap_or(false);
                if op_ok {
                    succeeded += 1;
                } else {
                    failed += 1;
                }
                outcomes.push(json!({
                    "goal": act.goal,
                    "node": act.node,
                    "kind": "op",
                    "ok": op_ok,
                }));
            }
            Err(e) => {
                failed += 1;
                outcomes.push(json!({
                    "goal": act.goal,
                    "node": act.node,
                    "kind": "op",
                    "ok": false,
                    "error": e.message,
                }));
            }
        }
    }

    for res in agent_results {
        if res["ok"].as_bool().unwrap_or(false) {
            succeeded += 1;
        } else {
            failed += 1;
        }
        outcomes.push(res);
    }

    let dispatched = outcomes.len();
    let (_, after_state, after_graphs) = load_repo_and_graphs(g, false)?;
    let after_portfolio = eval_portfolio(&after_state, &after_graphs, opts.goal_filter.as_ref())?;
    let eligible_remaining = after_portfolio
        .actions
        .iter()
        .filter(|a| {
            a.get("node")
                .and_then(Value::as_str)
                .is_none_or(|n| !opts.exclude_nodes.iter().any(|ex| ex == n))
        })
        .count();
    let after_now = read_now()?;

    let tick_report = json!({
        "ok": true,
        "cycle": cycle,
        "pid": std::process::id(),
        "timestamp": after_now,
        "mass_expiry": false,
        "dispatched": dispatched,
        "succeeded": succeeded,
        "failed": failed,
        "claim_errors": claim_errors,
        "outcomes": outcomes,
        "eligible_remaining": eligible_remaining,
        "needs_human": after_portfolio.needs_human.len(),
        "waiting": after_portfolio.waiting.len(),
        "running": after_portfolio.running.len(),
    });

    write_heartbeat(&git.repo_root, &tick_report, after_now)?;
    append_event(
        &git.repo_root,
        &json!({
            "cycle": cycle,
            "event": "tick",
            "ts": after_now,
            "dispatched": dispatched,
            "succeeded": succeeded,
            "failed": failed,
            "eligible_remaining": after_portfolio.actions.len(),
            "needs_human": after_portfolio.needs_human.len(),
        }),
    );

    Ok(tick_report)
}

fn run_single_agent_worker(
    g: &GlobalOpts,
    worker: &ClaimedWorker,
    renew_every_secs: u64,
    cas_lock: &Mutex<()>,
    shutdown: &Arc<AtomicBool>,
) -> Value {
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let done_flag = Arc::new(AtomicBool::new(false));

    let hb_cancel = Arc::clone(&cancel_flag);
    let hb_done = Arc::clone(&done_flag);
    let hb_shutdown = Arc::clone(shutdown);
    let goal_str = worker.goal.to_string();
    let node_name = worker.node.clone();
    let attempt = worker.attempt;

    // Background heartbeat thread renews lease and cancels worker immediately on input drift or shutdown.
    let exec_result = std::thread::scope(|scope| {
        let hb_thread = scope.spawn(|| {
            let sleep_step = Duration::from_millis(200);
            let mut elapsed = Duration::ZERO;
            let renew_period = Duration::from_secs(renew_every_secs);
            while !hb_done.load(Ordering::Relaxed) {
                if hb_shutdown.load(Ordering::Relaxed) {
                    hb_cancel.store(true, Ordering::Relaxed);
                    break;
                }
                std::thread::sleep(sleep_step);
                elapsed += sleep_step;
                if elapsed >= renew_period && !hb_done.load(Ordering::Relaxed) {
                    elapsed = Duration::ZERO;
                    let _guard = cas_lock.lock().unwrap();
                    match run_renew(
                        g,
                        RenewArgs {
                            goal: goal_str.clone(),
                            node: node_name.clone(),
                            attempt,
                        },
                    ) {
                        Ok(v) => {
                            if v.get("inputs_changed").and_then(Value::as_bool) == Some(true) {
                                hb_cancel.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                        Err(_) => {
                            hb_cancel.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
        });

        let res = execute_adapter(
            &worker.adapter,
            &worker.worktree,
            &worker.card,
            Arc::clone(&cancel_flag),
        );
        done_flag.store(true, Ordering::Relaxed);
        let _ = hb_thread.join();
        res
    });

    match exec_result {
        Ok(exec) if !exec.timed_out && !exec.cancelled && exec.exit_code == Some(0) => {
            if let Some(blocked) = exec.blocked_json {
                return submit_or_abandon(
                    g,
                    cas_lock,
                    worker,
                    None,
                    Some(blocked),
                    exec.artifact_bytes,
                    exec.elapsed_ms,
                );
            }
            if let Some(out_val) = exec.output_json {
                if let Err(err_msg) = commit_sandbox_worktree_changes(g, worker) {
                    return abandon_worker(g, cas_lock, worker, &err_msg, exec.elapsed_ms);
                }
                return submit_or_abandon(
                    g,
                    cas_lock,
                    worker,
                    Some(out_val),
                    None,
                    exec.artifact_bytes,
                    exec.elapsed_ms,
                );
            }
            abandon_worker(
                g,
                cas_lock,
                worker,
                "adapter exited 0 without JSON output",
                exec.elapsed_ms,
            )
        }
        Ok(exec) => abandon_worker(g, cas_lock, worker, &exec.diagnostic, exec.elapsed_ms),
        Err(e) => abandon_worker(g, cas_lock, worker, &e.message, 0),
    }
}

fn commit_sandbox_worktree_changes(
    g: &GlobalOpts,
    worker: &ClaimedWorker,
) -> std::result::Result<(), String> {
    if crate::exec::sandbox_user().is_none() {
        return Ok(());
    }
    let git = crate::cli::discover_git(g).map_err(|e| e.message)?;
    let status = git
        .run_in(&worker.worktree, &["status", "--porcelain"], None, &[])
        .map_err(|e| e.message)?;
    if status.rc != 0 {
        return Err(format!("git status failed: {}", status.stderr.trim()));
    }
    if status.stdout.is_empty() {
        return Ok(());
    }
    let add = git
        .run_in(&worker.worktree, &["add", "-A"], None, &[])
        .map_err(|e| e.message)?;
    if add.rc != 0 {
        return Err(format!("git add -A failed: {}", add.stderr.trim()));
    }
    let msg = format!("work: {} attempt {}", worker.node, worker.attempt);
    let commit = git
        .run_in(&worker.worktree, &["commit", "-m", &msg], None, &[])
        .map_err(|e| e.message)?;
    if commit.rc != 0 {
        return Err(format!("git commit failed: {}", commit.stderr.trim()));
    }
    Ok(())
}

fn submit_or_abandon(
    g: &GlobalOpts,
    cas_lock: &Mutex<()>,
    worker: &ClaimedWorker,
    output_json: Option<Value>,
    blocked_json: Option<Value>,
    artifact_bytes: Option<Vec<u8>>,
    elapsed_ms: u64,
) -> Value {
    let Ok(mut out_tmp) = NamedTempFile::new() else {
        return abandon_worker(
            g,
            cas_lock,
            worker,
            "failed creating temp submit file",
            elapsed_ms,
        );
    };
    let mut art_tmp_opt: Option<NamedTempFile> = None;

    let (output_arg, blocked_arg) = if let Some(val) = output_json {
        if out_tmp.write_all(val.to_string().as_bytes()).is_err() {
            return abandon_worker(
                g,
                cas_lock,
                worker,
                "failed writing output file",
                elapsed_ms,
            );
        }
        (Some(out_tmp.path().to_path_buf()), None)
    } else if let Some(bval) = blocked_json {
        if out_tmp.write_all(bval.to_string().as_bytes()).is_err() {
            return abandon_worker(
                g,
                cas_lock,
                worker,
                "failed writing blocked file",
                elapsed_ms,
            );
        }
        (None, Some(out_tmp.path().to_path_buf()))
    } else {
        return abandon_worker(g, cas_lock, worker, "missing output payload", elapsed_ms);
    };

    let artifact_arg = if let Some(bytes) = artifact_bytes {
        if let Ok(mut atmp) = NamedTempFile::new() {
            if atmp.write_all(&bytes).is_ok() {
                let p = atmp.path().to_path_buf();
                art_tmp_opt = Some(atmp);
                Some(p)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let _guard = cas_lock.lock().unwrap();
    let res = run_submit(
        g,
        SubmitArgs {
            goal: worker.goal.to_string(),
            node: worker.node.clone(),
            attempt: worker.attempt,
            holder: worker.holder.clone(),
            output: output_arg,
            blocked: blocked_arg,
            artifact: artifact_arg,
        },
    );
    drop(art_tmp_opt);

    match res {
        Ok(sub) => json!({
            "goal": worker.goal,
            "node": worker.node,
            "kind": "agent",
            "attempt": worker.attempt,
            "ok": true,
            "status": sub.get("status").cloned().unwrap_or_else(|| json!("done")),
            "elapsed_ms": elapsed_ms,
        }),
        Err(e) => {
            drop(_guard);
            abandon_worker(
                g,
                cas_lock,
                worker,
                &format!("submit rejected: {}", e.message),
                elapsed_ms,
            )
        }
    }
}

fn abandon_worker(
    g: &GlobalOpts,
    cas_lock: &Mutex<()>,
    worker: &ClaimedWorker,
    reason: &str,
    elapsed_ms: u64,
) -> Value {
    let _guard = cas_lock.lock().unwrap();
    let _ = run_abandon(
        g,
        AbandonArgs {
            goal: worker.goal.to_string(),
            node: worker.node.clone(),
            attempt: worker.attempt,
            force: true,
            note: Some(reason.to_string()),
        },
    );
    json!({
        "goal": worker.goal,
        "node": worker.node,
        "kind": "agent",
        "attempt": worker.attempt,
        "ok": false,
        "abandoned": true,
        "error": reason,
        "elapsed_ms": elapsed_ms,
    })
}

/// Runs the factory supervisor loop until `once`, `max_cycles`, idle exit, or SIGINT/SIGTERM.
pub fn run_daemon(g: &GlobalOpts, opts: &FactoryOpts) -> Result<Value> {
    install_signal_handlers();
    SIGNAL_SHUTDOWN.store(false, Ordering::SeqCst);
    let shutdown = Arc::new(AtomicBool::new(false));

    let mut cycle = 0_u64;
    let mut total_dispatched = 0_usize;
    let mut total_succeeded = 0_usize;
    let mut total_failed = 0_usize;
    let mut last_tick = Value::Null;
    let stopped_reason: String;

    loop {
        if SIGNAL_SHUTDOWN.load(Ordering::Relaxed) {
            shutdown.store(true, Ordering::Relaxed);
            stopped_reason = "signal".into();
            break;
        }
        cycle += 1;

        match run_tick(g, opts, cycle, &shutdown) {
            Ok(tick) => {
                let dispatched = tick["dispatched"].as_u64().unwrap_or(0) as usize;
                let succ = tick["succeeded"].as_u64().unwrap_or(0) as usize;
                let fail = tick["failed"].as_u64().unwrap_or(0) as usize;
                let eligible = tick["eligible_remaining"].as_u64().unwrap_or(0);
                let running = tick["running"].as_u64().unwrap_or(0);
                total_dispatched += dispatched;
                total_succeeded += succ;
                total_failed += fail;
                last_tick = tick;

                if opts.once {
                    stopped_reason = "once".into();
                    break;
                }
                if opts.max_cycles.is_some_and(|m| cycle >= m) {
                    stopped_reason = "max_cycles".into();
                    break;
                }
                if opts.stop_when_idle && dispatched == 0 && eligible == 0 && running == 0 {
                    stopped_reason = "idle".into();
                    break;
                }
                if eligible == 0 && dispatched == 0 {
                    std::thread::sleep(Duration::from_millis(opts.interval_ms.max(50)));
                }
            }
            Err(e) if e.code == ErrorCode::MassExpiry => {
                stopped_reason = "mass_expiry".into();
                return Ok(json!({
                    "ok": false,
                    "stopped_reason": stopped_reason,
                    "cycles": cycle,
                    "error": e.envelope(None)["error"],
                }));
            }
            Err(e) => return Err(e),
        }
    }

    Ok(json!({
        "ok": true,
        "stopped_reason": stopped_reason,
        "cycles": cycle,
        "total_dispatched": total_dispatched,
        "total_succeeded": total_succeeded,
        "total_failed": total_failed,
        "last_tick": last_tick,
    }))
}

/// Returns current factory heartbeat, portfolio summary, and recent supervisor events.
pub fn factory_status(g: &GlobalOpts) -> Result<Value> {
    let (git, state, graphs) = load_repo_and_graphs(g, false)?;
    let portfolio = eval_portfolio(&state, &graphs, None)?;

    let hb: Value = std::fs::read(heartbeat_path(&git.repo_root))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);

    let recent_events: Vec<Value> = std::fs::read_to_string(events_path(&git.repo_root))
        .ok()
        .map(|text| {
            text.lines()
                .rev()
                .take(20)
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        })
        .unwrap_or_default();

    Ok(json!({
        "ok": true,
        "heartbeat": hb,
        "eligible_actions": portfolio.actions.len(),
        "needs_human": portfolio.needs_human,
        "waiting": portfolio.waiting.len(),
        "running": portfolio.running,
        "recent_events": recent_events,
    }))
}

fn write_heartbeat(repo_root: &Path, report: &Value, now: i64) -> Result<()> {
    let path = heartbeat_path(repo_root);
    let rt_ignore = repo_root.join(".zzzops").join("runtime").join(".gitignore");
    if !rt_ignore.exists() {
        let _ = atomic_write(&rt_ignore, b"*\n");
    }
    let lock_path = path.with_extension("json.lock");
    let _guard = FileLock::acquire(&lock_path, 5_000)?;
    let mut payload = report.clone();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("updated_at".into(), json!(now));
    }
    let encoded = serde_json::to_vec_pretty(&payload).map_err(|e| {
        Refused::new(
            ErrorCode::EngineBug,
            format!("failed serializing heartbeat: {e}"),
        )
    })?;
    atomic_write(&path, &encoded)
}

fn append_event(repo_root: &Path, event: &Value) {
    let path = events_path(repo_root);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(fh, "{event}");
    }
}

#[cfg(unix)]
extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    SIGNAL_SHUTDOWN.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
fn install_signal_handlers() {
    // SAFETY: handle_termination_signal only writes an AtomicBool (lock-free, async-signal-safe).
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}
