//! `zzzzops ci-run`: drives a GitHub Actions event to a mergeable PR without merging.

use crate::ci::comment::{
    render_setup_comment, render_status_comment, upsert_sticky_comment, SETUP_MARKER, STATUS_MARKER,
};
use crate::ci::event::{classify, CiEvent};
use crate::ci::state::{
    ensure_goal_for_event, extract_pr_info, is_local_pr, mark_pr_ready, push_zzzops_refs,
};
use crate::cli::bootstrap::{self, BootstrapArgs};
use crate::cli::decisions::{run_reopen, ReopenArgs};
use crate::cli::{discover_git, eval_portfolio, load_repo_and_graphs, CliOutput, GlobalOpts};
use crate::engine::stability::reset_node_failures;
use crate::error::{ErrorCode, Refused, Result};
use crate::factory::supervisor::{run_tick, FactoryOpts};
use crate::git::store::{delete_lease_cas, is_offline};
use clap::Args;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const MAX_CI_CYCLES: u64 = 200;

#[derive(Debug, Clone, Args)]
pub struct CiRunArgs {
    #[arg(long, help = "GitHub event name (defaults to GITHUB_EVENT_NAME)")]
    pub event_name: Option<String>,
    #[arg(
        long,
        help = "Path to GitHub event JSON payload (defaults to GITHUB_EVENT_PATH)"
    )]
    pub event_path: Option<PathBuf>,
    #[arg(long, default_value_t = 3)]
    pub max_repair_rounds: u32,
    #[arg(long, default_value = "zzzzops[bot]")]
    pub bot_login: String,
    #[arg(
        long,
        help = "Override factory adapter (defaults to ZZZOPS_CI_ADAPTER or nvidia-parallel)"
    )]
    pub adapter: Option<String>,
    #[arg(
        long,
        help = "Maximum concurrent factory workers (defaults to ZZZOPS_CI_MAX_WORKERS or 2)"
    )]
    pub max_workers: Option<usize>,
}

enum DriveOutcome {
    ReadyForMerge,
    NeedsHuman {
        reason: String,
        failures: Vec<String>,
    },
    Failed {
        reason: String,
        failures: Vec<String>,
    },
}

pub fn run(g: &GlobalOpts, args: CiRunArgs) -> Result<CliOutput> {
    let event_name = resolve_opt_env(args.event_name.clone(), "GITHUB_EVENT_NAME", "--event-name")?;
    let event_path = match &args.event_path {
        Some(p) => p.clone(),
        None => std::env::var_os("GITHUB_EVENT_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| {
                Refused::new(ErrorCode::Usage, "missing --event-path / GITHUB_EVENT_PATH")
            })?,
    };
    let raw = std::fs::read(&event_path).map_err(|e| {
        Refused::new(
            ErrorCode::Usage,
            format!("failed reading {}: {e}", event_path.display()),
        )
    })?;
    let payload: Value = serde_json::from_slice(&raw)
        .map_err(|e| Refused::new(ErrorCode::Validation, format!("invalid event JSON: {e}")))?;

    let event = classify(&event_name, &payload, &args.bot_login);
    let repo_full = payload["repository"]["full_name"]
        .as_str()
        .map(String::from);
    let repo_url = payload["repository"]["html_url"].as_str();

    let res = run_classified(g, &args, event, &payload, repo_full.as_deref(), repo_url);
    push_zzzops_refs(g);
    res
}

fn run_classified(
    g: &GlobalOpts,
    args: &CiRunArgs,
    event: CiEvent,
    payload: &Value,
    repo_full: Option<&str>,
    repo_url: Option<&str>,
) -> Result<CliOutput> {
    if let CiEvent::Ignore { reason } = event {
        eprintln!("ci-run: ignored event ({reason})");
        return Ok(outcome_out("ignored", None, None, Some(reason), 0));
    }

    if std::env::var("ZZZOPS_KEY_PRESENT").as_deref() != Ok("1") {
        let (target_num, is_pr) = event_target(&event);
        if !is_offline(g.offline) {
            let root = discover_git(g)
                .map(|git| git.repo_root)
                .unwrap_or_else(|_| {
                    g.repo
                        .clone()
                        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
                });
            let body = render_setup_comment(repo_url);
            upsert_sticky_comment(&root, repo_full, target_num, is_pr, SETUP_MARKER, &body)?;
        }
        eprintln!("ci-run: ZZZOPS_KEY_PRESENT!=1; posted setup comment on #{target_num}");
        return Ok(outcome_out(
            "missing_secret",
            None,
            None,
            Some("NVIDIA_API_KEY secret is not configured"),
            0,
        ));
    }

    let git = discover_git(g)?;
    if !git.repo_root.join(".zzzops").join("POLICY.json").is_file() {
        eprintln!("ci-run: bootstrapping .zzzops/ with commit=false");
        bootstrap::run(
            g,
            BootstrapArgs {
                dir: Some(git.repo_root.clone()),
                dry_run: false,
                force: false,
                commit: false,
            },
        )?;
    }

    let Some(gid) = ensure_goal_for_event(g, &event, payload)? else {
        return Ok(outcome_out(
            "ignored",
            None,
            None,
            Some("no_matching_goal"),
            0,
        ));
    };

    let drive = drive_goal(g, args, gid)?;
    let (_git, state, _graphs) = load_repo_and_graphs(g, false)?;
    let doc = state.goals.get(&gid).cloned().unwrap_or_else(|| json!({}));
    let (pr_number, pr_url) = extract_pr_info(&doc);
    let (target_num, is_pr) = event_target(&event);
    let online = !is_offline(g.offline) && state.remote.is_some();

    let (outcome_str, reason_opt, exit_code) = match drive {
        DriveOutcome::ReadyForMerge => {
            if online {
                if let Some(num) = pr_number.filter(|_| !is_local_pr(pr_url.as_deref())) {
                    mark_pr_ready(&git.repo_root, num)?;
                    let body = render_status_comment(gid, &doc, "ready_for_merge", None, &[]);
                    upsert_sticky_comment(
                        &git.repo_root,
                        repo_full,
                        num,
                        true,
                        STATUS_MARKER,
                        &body,
                    )?;
                }
            }
            ("ready_for_merge", None, 0)
        }
        DriveOutcome::NeedsHuman { reason, failures } => {
            if online {
                let (cnum, cis_pr) = pr_number
                    .filter(|_| !is_local_pr(pr_url.as_deref()))
                    .map(|n| (n, true))
                    .unwrap_or((target_num, is_pr));
                let body =
                    render_status_comment(gid, &doc, "needs_human", Some(&reason), &failures);
                let _ = upsert_sticky_comment(
                    &git.repo_root,
                    repo_full,
                    cnum,
                    cis_pr,
                    STATUS_MARKER,
                    &body,
                );
            }
            ("needs_human", Some(reason), 0)
        }
        DriveOutcome::Failed { reason, failures } => {
            if online {
                let (cnum, cis_pr) = pr_number
                    .filter(|_| !is_local_pr(pr_url.as_deref()))
                    .map(|n| (n, true))
                    .unwrap_or((target_num, is_pr));
                let body = render_status_comment(gid, &doc, "failed", Some(&reason), &failures);
                let _ = upsert_sticky_comment(
                    &git.repo_root,
                    repo_full,
                    cnum,
                    cis_pr,
                    STATUS_MARKER,
                    &body,
                );
            }
            ("failed", Some(reason), 1)
        }
    };

    Ok(outcome_out(
        outcome_str,
        Some(gid),
        pr_url.as_deref(),
        reason_opt.as_deref(),
        exit_code,
    ))
}

fn drive_goal(g: &GlobalOpts, args: &CiRunArgs, gid: u64) -> Result<DriveOutcome> {
    let adapter = args
        .adapter
        .clone()
        .or_else(|| {
            std::env::var("ZZZOPS_CI_ADAPTER")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| {
            if std::env::var("ZZZOPS_ADAPTER_CMD").is_ok_and(|v| !v.trim().is_empty()) {
                "script".into()
            } else {
                "nvidia-parallel".into()
            }
        });
    let max_workers = args
        .max_workers
        .or_else(|| {
            std::env::var("ZZZOPS_CI_MAX_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(2)
        .max(1);

    let opts = FactoryOpts {
        max_workers: Some(max_workers),
        interval_ms: 100,
        adapter: Some(adapter),
        holder_prefix: "ci".into(),
        stop_when_idle: true,
        goal_filter: Some(BTreeSet::from([gid])),
        exclude_nodes: vec!["merge".into()],
        ..Default::default()
    };

    // Single-runner concurrency per Issue/PR means any pre-existing lease on this goal
    // is an orphan left by an interrupted CI run; clear it before starting cycles.
    if let Ok((git, state, _)) = load_repo_and_graphs(g, false) {
        for ((lease_gid, node), lease) in &state.leases {
            if *lease_gid == gid {
                if let Err(err) =
                    delete_lease_cas(&git, state.remote.as_deref(), gid, node, &lease.tip)
                {
                    eprintln!("ci-run: failed clearing orphan lease G{gid}/{node}: {err}");
                }
            }
        }
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    let mut counted_gate_failures: BTreeSet<(String, u64)> = BTreeSet::new();
    let mut repair_rounds: u32 = 0;

    for cycle in 1..=MAX_CI_CYCLES {
        let (git, state, graphs) = load_repo_and_graphs(g, false)?;
        let doc = state.goals.get(&gid).cloned().unwrap_or_else(|| json!({}));
        let portfolio = eval_portfolio(&state, &graphs, Some(&BTreeSet::from([gid])))?;
        let Some(ge) = portfolio.goals.get(&gid) else {
            return Ok(DriveOutcome::Failed {
                reason: format!("goal G{gid} missing"),
                failures: Vec::new(),
            });
        };

        let non_merge_actions: Vec<&Value> = ge
            .actions
            .iter()
            .filter(|a| a["node"].as_str() != Some("merge"))
            .collect();
        let non_merge_waiting: Vec<&Value> = ge
            .waiting
            .iter()
            .filter(|w| w["node"].as_str() != Some("merge"))
            .collect();
        if non_merge_actions.is_empty() && ge.running.is_empty() && non_merge_waiting.is_empty() {
            let only_approve_merge = !ge.needs_human.is_empty()
                && ge
                    .needs_human
                    .iter()
                    .all(|n| n["node"].as_str() == Some("approve_merge"));
            if only_approve_merge
                || (ge.needs_human.is_empty()
                    && !ge.actions.is_empty()
                    && ge
                        .actions
                        .iter()
                        .all(|a| a["node"].as_str() == Some("merge")))
            {
                return Ok(DriveOutcome::ReadyForMerge);
            }
            if !ge.needs_human.is_empty() {
                let failures: Vec<String> = ge
                    .needs_human
                    .iter()
                    .filter_map(|h| {
                        h["question"]
                            .as_str()
                            .or(h["node"].as_str())
                            .map(String::from)
                    })
                    .collect();
                return Ok(DriveOutcome::NeedsHuman {
                    reason: format!("waiting on human decision ({})", failures.join(", ")),
                    failures,
                });
            }
            return Ok(DriveOutcome::Failed {
                reason: format!("goal G{gid} stopped unexpectedly"),
                failures: Vec::new(),
            });
        }

        if let Some((gate_node, attempt, failures)) =
            latest_gate_failure(&doc, &mut counted_gate_failures)
        {
            if repair_rounds >= args.max_repair_rounds {
                return Ok(DriveOutcome::NeedsHuman {
                    reason: format!("exhausted max_repair_rounds ({})", args.max_repair_rounds),
                    failures,
                });
            }
            repair_rounds += 1;
            if let Err(e) = reset_node_failures(&git.repo_root, gid, &gate_node) {
                eprintln!(
                    "warning: reset_node_failures failed for G{gid} {gate_node}: {}",
                    e.message
                );
            }
            if ge
                .nodes
                .get("implement")
                .is_some_and(|n| n.start_reason != Some("reopened"))
            {
                if let Err(e) = run_reopen(
                    g,
                    ReopenArgs {
                        goal: gid.to_string(),
                        node: "implement".into(),
                        note: format!("ci_gate finding from {gate_node} attempt {attempt}"),
                    },
                ) {
                    eprintln!("warning: run_reopen failed for G{gid}: {}", e.message);
                }
            }
        }

        let tick = run_tick(g, &opts, cycle, &shutdown)?;
        if let Some(err_msg) = first_tick_error(&tick) {
            if err_msg.contains("pr head moved")
                || err_msg.contains("timed out")
                || err_msg.contains("atomic push lost race")
                || err_msg.contains("claim_lost")
            {
                return Ok(DriveOutcome::NeedsHuman {
                    reason: err_msg.clone(),
                    failures: vec![err_msg],
                });
            }
            if tick["dispatched"].as_u64().unwrap_or(0) == 0
                || tick["succeeded"].as_u64().unwrap_or(0) == 0
            {
                return Ok(DriveOutcome::Failed {
                    reason: err_msg.clone(),
                    failures: vec![err_msg],
                });
            }
        }
    }

    Ok(DriveOutcome::NeedsHuman {
        reason: format!("exceeded {MAX_CI_CYCLES} factory cycles"),
        failures: load_repo_and_graphs(g, false)?
            .1
            .goals
            .get(&gid)
            .map(collect_open_findings)
            .unwrap_or_default(),
    })
}

fn latest_gate_failure(
    doc: &Value,
    seen: &mut BTreeSet<(String, u64)>,
) -> Option<(String, u64, Vec<String>)> {
    let records = doc.get("records")?.as_object()?;
    for node in ["integrate", "publish"] {
        let Some(rec) = records.get(node) else {
            continue;
        };
        let ok = rec.get("ok").and_then(Value::as_bool).unwrap_or(true);
        let attempt = rec.get("attempt").and_then(Value::as_u64).unwrap_or(1);
        if !ok && seen.insert((node.to_string(), attempt)) {
            return Some((node.to_string(), attempt, collect_open_findings(doc)));
        }
    }
    None
}

fn collect_open_findings(doc: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(records) = doc.get("records").and_then(Value::as_object) else {
        return out;
    };
    for rec in records.values() {
        if let Some(arr) = rec.get("findings").and_then(Value::as_array) {
            for f in arr {
                if f.get("status").and_then(Value::as_str) == Some("open") {
                    if let Some(txt) = f.get("text").and_then(Value::as_str) {
                        out.push(txt.to_string());
                    }
                }
            }
        }
    }
    out
}

fn first_tick_error(tick: &Value) -> Option<String> {
    if let Some(msg) = tick
        .get("claim_errors")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|ce| ce.get("error"))
        .and_then(Value::as_str)
    {
        return Some(msg.to_string());
    }
    tick.get("outcomes")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|o| o.get("error").and_then(Value::as_str).map(String::from))
}

fn resolve_opt_env(opt: Option<String>, env_key: &str, flag: &str) -> Result<String> {
    opt.filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var(env_key).ok().filter(|s| !s.trim().is_empty()))
        .ok_or_else(|| Refused::new(ErrorCode::Usage, format!("missing {flag} / {env_key}")))
}

fn event_target(event: &CiEvent) -> (u64, bool) {
    match event {
        CiEvent::IssueOpened { number, .. } => (*number, false),
        CiEvent::PrUpdated { pr, .. } | CiEvent::PrReviewRequested { pr, .. } => (pr.number, true),
        CiEvent::Command { number, is_pr, .. } => (*number, *is_pr),
        CiEvent::Ignore { .. } => (0, false),
    }
}

fn outcome_out(
    outcome: &str,
    goal: Option<u64>,
    pr_url: Option<&str>,
    reason: Option<&str>,
    exit_code: u8,
) -> CliOutput {
    let val = json!({ "outcome": outcome, "goal": goal, "pr_url": pr_url, "reason": reason });
    if exit_code == 0 {
        CliOutput::Json(val)
    } else {
        CliOutput::JsonExit(val, exit_code)
    }
}
