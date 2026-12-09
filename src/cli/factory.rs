//! Factory supervisor CLI verbs: `factory tick|run|status|adapters`.

use crate::cli::{load_repo_and_graphs, GlobalOpts};
use crate::error::Result;
use crate::factory::agents::list_adapters;
use crate::factory::supervisor::{factory_status, run_daemon, run_tick, FactoryOpts};
use clap::{Args, Subcommand};
use serde_json::Value;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Debug, Clone, Args)]
pub struct FactoryArgs {
    #[command(subcommand)]
    pub cmd: FactoryCmd,
}

#[derive(Debug, Clone, Subcommand)]
pub enum FactoryCmd {
    /// Execute one bounded parallel dispatch cycle.
    Tick(FactoryTickArgs),
    /// Run the autonomous factory supervisor loop until idle, max-cycles, or SIGINT/SIGTERM.
    Run(FactoryRunArgs),
    /// Show factory watchdog heartbeat, active leases, human queue, and recent events.
    Status,
    /// List declarative agent adapters and host availability.
    Adapters,
}

#[derive(Debug, Clone, Args)]
pub struct FactoryTickArgs {
    #[arg(long)]
    pub max_workers: Option<usize>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub ops_only: bool,
    #[arg(long)]
    pub adapter: Option<String>,
    #[arg(long, default_value = "factory")]
    pub holder_prefix: String,
}

#[derive(Debug, Clone, Args)]
pub struct FactoryRunArgs {
    #[arg(long)]
    pub max_workers: Option<usize>,
    #[arg(long, default_value_t = 2000)]
    pub interval_ms: u64,
    #[arg(long)]
    pub once: bool,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub ops_only: bool,
    #[arg(long)]
    pub adapter: Option<String>,
    #[arg(long, default_value = "factory")]
    pub holder_prefix: String,
    #[arg(long)]
    pub max_cycles: Option<u64>,
    #[arg(long)]
    pub stop_when_idle: bool,
}

pub fn run(g: &GlobalOpts, args: FactoryArgs) -> Result<Value> {
    match args.cmd {
        FactoryCmd::Tick(t) => {
            let opts = FactoryOpts {
                max_workers: t.max_workers,
                once: true,
                dry_run: t.dry_run,
                ops_only: t.ops_only,
                adapter: t.adapter,
                holder_prefix: t.holder_prefix,
                ..Default::default()
            };
            let shutdown = Arc::new(AtomicBool::new(false));
            run_tick(g, &opts, 1, &shutdown)
        }
        FactoryCmd::Run(r) => {
            let opts = FactoryOpts {
                max_workers: r.max_workers,
                interval_ms: r.interval_ms,
                once: r.once,
                dry_run: r.dry_run,
                ops_only: r.ops_only,
                adapter: r.adapter,
                holder_prefix: r.holder_prefix,
                max_cycles: r.max_cycles,
                stop_when_idle: r.stop_when_idle,
                ..Default::default()
            };
            run_daemon(g, &opts)
        }
        FactoryCmd::Status => factory_status(g),
        FactoryCmd::Adapters => {
            let (_git, state, _) = load_repo_and_graphs(g, false)?;
            Ok(list_adapters(&state.policy))
        }
    }
}
