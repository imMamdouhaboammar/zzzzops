//! CLI command definitions, global options, and shared dispatch helpers.

pub mod bootstrap;
pub mod ci;
pub mod decisions;
pub mod doctor;
pub mod factory;
pub mod integrate;
pub mod lifecycle;
pub mod memory;
pub mod quality;
pub mod read;
pub mod releases;

use crate::capabilities::{build_id, CAPABILITIES};
use crate::engine::frontier::Portfolio;
use crate::error::{ErrorCode, Refused, Result};
use crate::git::runner::Git;
use crate::git::store::{load_state_with_opts, RepoState};
use crate::ops::KNOWN_OPS;
use crate::schema::workflow::Graph;
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Args)]
pub struct GlobalOpts {
    #[arg(
        long,
        global = true,
        help = "Git remote name (defaults to origin if configured)"
    )]
    pub remote: Option<String>,
    #[arg(long, global = true, help = "Integration branch override")]
    pub integration: Option<String>,
    #[arg(long, global = true, help = "Repository or worktree directory")]
    pub repo: Option<PathBuf>,
    #[arg(long, global = true, help = "Read-only policy ref preview")]
    pub policy_ref: Option<String>,
    #[arg(
        long,
        global = true,
        default_value = "zzzops",
        help = "Git ref namespace prefix"
    )]
    pub namespace: String,
    #[arg(long, global = true, help = "Emit JSON output")]
    pub json: bool,
    #[arg(long, global = true, help = "Skip remote Git network fetches")]
    pub offline: bool,
}

#[derive(Debug, Parser)]
#[command(
    name = "zzzzops",
    about = "Git-native workflow coordination engine for coding agents",
    version
)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalOpts,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize .zzzops/ policy, workflow, and prompts from embedded templates.
    Bootstrap(bootstrap::BootstrapArgs),
    /// Show prioritized eligible actions, human decisions, waiting, and running leases.
    Next(read::NextArgs),
    /// Inspect one goal document, node states, and commit tip.
    Show(read::ShowArgs),
    /// Create a durable Git-native goal from a JSON spec file.
    New(lifecycle::NewArgs),
    /// Claim a workflow node lease (prints task card for agents, runs ops directly).
    Start(lifecycle::StartArgs),
    /// Submit agent node outputs or a blocked question.
    Submit(lifecycle::SubmitArgs),
    /// Renew an active lease and check for input drift.
    Renew(lifecycle::RenewArgs),
    /// Abandon an active lease so the node can be reclaimed.
    Abandon(lifecycle::AbandonArgs),
    /// Record a fenced human decision or approval.
    Answer(decisions::AnswerArgs),
    /// Reopen a finished node for re-execution.
    Reopen(decisions::ReopenArgs),
    /// Preview or apply atomic edits across one or more goals.
    Edit(decisions::EditArgs),
    /// Validate repository policy, workflow, environment, or goals.
    Validate(read::ValidateArgs),
    /// Manage numbered release lines and insertable maintenance releases.
    Release(releases::ReleaseArgs),
    /// Start a production hotfix line.
    Hotfix(releases::HotfixArgs),
    /// Run built-in stdio JSON-RPC 2.0 MCP server.
    Mcp,
    /// Run QualityLayer changed-file scanners, receipts, or Done-means inspection.
    Quality(quality::QualityArgs),
    /// Parse Done-means contract points for a goal.
    DoneMeans(quality::GoalOnlyArgs),
    /// Record a human attestation on a `user`-classified Done-means point.
    Attest(quality::AttestArgs),
    /// Manage local persistent project memory (add, search, list, export, import).
    Memory(memory::MemoryArgs),
    /// Run or inspect the autonomous Rust Software Factory supervisor.
    Factory(factory::FactoryArgs),
    /// Run repository, worktree, lease, scanner, and stability diagnostics.
    Doctor(doctor::DoctorArgs),
    /// Integrate zzzzops MCP server and Agent Skill into Antigravity, Claude, Codex, Cursor, and OpenCode.
    Integrate(integrate::IntegrateArgs),
    /// Drive a GitHub Actions event to a mergeable PR without merging.
    CiRun(ci::CiRunArgs),
    /// Print engine version and capability summary.
    Version,
}

pub enum CliOutput {
    Json(Value),
    JsonExit(Value, u8),
    Text(String),
    Silent,
}

pub fn dispatch(cli: Cli) -> Result<CliOutput> {
    let g = &cli.global;
    match cli.command {
        Command::Version => Ok(CliOutput::Json(json!({
            "ok": true,
            "build": build_id(),
            "capabilities": CAPABILITIES,
        }))),
        Command::Mcp => {
            crate::mcp::serve_stdio(g)?;
            Ok(CliOutput::Silent)
        }
        Command::Bootstrap(args) => bootstrap::run(g, args).map(CliOutput::Json),
        Command::Next(args) => read::run_next(g, args).map(CliOutput::Json),
        Command::Show(args) => read::run_show(g, args),
        Command::Validate(args) => read::run_validate(g, args).map(CliOutput::Json),
        Command::New(args) => lifecycle::run_new(g, args).map(CliOutput::Json),
        Command::Start(args) => lifecycle::run_start(g, args).map(CliOutput::Json),
        Command::Submit(args) => lifecycle::run_submit(g, args).map(CliOutput::Json),
        Command::Renew(args) => lifecycle::run_renew(g, args).map(CliOutput::Json),
        Command::Abandon(args) => lifecycle::run_abandon(g, args).map(CliOutput::Json),
        Command::Answer(args) => decisions::run_answer(g, args).map(CliOutput::Json),
        Command::Reopen(args) => decisions::run_reopen(g, args).map(CliOutput::Json),
        Command::Edit(args) => decisions::run_edit(g, args).map(CliOutput::Json),
        Command::Release(args) => releases::run_release(g, args).map(CliOutput::Json),
        Command::Hotfix(args) => releases::run_hotfix(g, args).map(CliOutput::Json),
        Command::Quality(args) => quality::run(g, args).map(CliOutput::Json),
        Command::DoneMeans(args) => quality::run_done_means(g, &args.goal).map(CliOutput::Json),
        Command::Attest(args) => quality::run_attest(g, args).map(CliOutput::Json),
        Command::Memory(args) => memory::run(g, args).map(CliOutput::Json),
        Command::Factory(args) => factory::run(g, args).map(CliOutput::Json),
        Command::Doctor(args) => doctor::run(g, args).map(CliOutput::Json),
        Command::Integrate(args) => integrate::run(g, args).map(CliOutput::Json),
        Command::CiRun(args) => ci::run(g, args),
    }
}

pub fn discover_git(g: &GlobalOpts) -> Result<Git> {
    let start = match &g.repo {
        Some(p) => p.clone(),
        None => std::env::current_dir().map_err(|e| {
            Refused::new(ErrorCode::Environment, format!("failed reading cwd: {e}"))
        })?,
    };
    Git::discover(&start, &g.namespace)
}

pub fn load_repo_and_graphs(
    g: &GlobalOpts,
    writable: bool,
) -> Result<(Git, RepoState, BTreeMap<String, Graph>)> {
    if writable && g.policy_ref.is_some() {
        return Err(Refused::new(
            ErrorCode::Usage,
            "--policy-ref is read-only and cannot be used on mutating commands",
        ));
    }
    let git = discover_git(g)?;
    let state = load_state_with_opts(
        &git,
        g.remote.as_deref(),
        g.integration.as_deref(),
        g.policy_ref.as_deref(),
        KNOWN_OPS,
        g.offline,
    )?;
    if writable && !state.policy_branches.is_empty() {
        return Err(Refused::new(
            ErrorCode::PolicyBranch,
            format!(
                "open policy branch pauses writes: {}",
                state.policy_branches.join(", ")
            ),
        ));
    }
    let graphs = build_graphs(&state.workflow)?;
    Ok((git, state, graphs))
}

pub fn build_graphs(workflow: &Value) -> Result<BTreeMap<String, Graph>> {
    let mut map = BTreeMap::new();
    let Some(graphs) = workflow.get("graphs").and_then(Value::as_object) else {
        return Err(Refused::new(
            ErrorCode::PolicyInvalid,
            "workflow.graphs missing",
        ));
    };
    for (gname, gdef) in graphs {
        let g = Graph::build(gname, gdef).map_err(|e| Refused::new(ErrorCode::PolicyInvalid, e))?;
        map.insert(gname.clone(), g);
    }
    Ok(map)
}

pub fn eval_portfolio(
    state: &RepoState,
    graphs: &BTreeMap<String, Graph>,
    filter: Option<&std::collections::BTreeSet<u64>>,
) -> Result<Portfolio> {
    let now = crate::canon::read_now()?;
    Ok(crate::engine::frontier::evaluate_portfolio(
        state, graphs, now, filter,
    ))
}

pub fn load_json_file(path: &PathBuf, label: &str) -> Result<Value> {
    let bytes = std::fs::read(path).map_err(|e| {
        Refused::new(
            ErrorCode::Usage,
            format!("failed reading {label} file {}: {e}", path.display()),
        )
    })?;
    let val: Value = serde_json::from_slice(&bytes).map_err(|e| {
        Refused::new(
            ErrorCode::Validation,
            format!("invalid JSON in {label} file {}: {e}", path.display()),
        )
    })?;
    crate::canon::reject_floats(&val, label)?;
    Ok(val)
}

pub fn parse_goal_id(raw: &str) -> Result<u64> {
    let stripped = raw
        .strip_prefix('G')
        .or_else(|| raw.strip_prefix('g'))
        .unwrap_or(raw);
    stripped
        .parse::<u64>()
        .map_err(|_| Refused::new(ErrorCode::Usage, format!("invalid goal id: {raw:?}")))
}
