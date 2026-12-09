//! Deterministic operation registry and execution dispatch (SPEC §5).

pub mod base;
pub mod checks;
pub mod forward_port;
pub mod integrate;
pub mod lines;
pub mod merge;
pub mod pr_base;
pub mod quality;

use crate::engine::frontier::NodeEval;
use crate::error::{ErrorCode, Refused, Result};
use crate::git::runner::Git;
use crate::git::store::RepoState;
use serde_json::Value;

pub const KNOWN_OPS: &[&str] = &[
    "git.base",
    "checks.run",
    "quality.scan",
    "git.integrate",
    "github.merge",
    "github.pr_base",
    "github.pr_publish",
    "git.line_sync",
    "git.line_finish",
    "git.forward_prepare",
    "git.forward_finish",
];

pub struct OpContext<'a> {
    pub git: &'a Git,
    pub state: &'a RepoState,
    pub goal_id: u64,
    pub doc: &'a Value,
    pub node: &'a str,
    pub eval: &'a NodeEval,
    pub attempt: u64,
}

#[derive(Debug, Clone)]
pub struct OpOutcome {
    pub ok: bool,
    pub output: Value,
    pub findings: Vec<Value>,
}

pub fn run_op(op_name: &str, ctx: &OpContext<'_>) -> Result<OpOutcome> {
    match op_name {
        "git.base" => base::run(ctx),
        "checks.run" => checks::run(ctx),
        "quality.scan" => quality::run(ctx),
        "git.integrate" => integrate::run(ctx),
        "github.merge" => merge::run(ctx),
        "github.pr_base" => pr_base::run(ctx),
        "github.pr_publish" => Err(Refused::new(
            ErrorCode::OpError,
            "github.pr_publish not implemented yet",
        )),
        "git.line_sync" => lines::run_sync(ctx),
        "git.line_finish" => lines::run_finish(ctx),
        "git.forward_prepare" => forward_port::run_prepare(ctx),
        "git.forward_finish" => forward_port::run_finish(ctx),
        other => Err(Refused::new(
            ErrorCode::OpError,
            format!("unknown workflow op: {other:?}"),
        )),
    }
}
