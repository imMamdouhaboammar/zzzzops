//! Deterministic operation registry and execution dispatch (SPEC §5).

pub mod base;
pub mod checks;
pub mod forward_port;
pub mod integrate;
pub mod lines;
pub mod merge;
pub mod pr_base;
pub mod pr_publish;
pub mod quality;

use crate::engine::frontier::NodeEval;
use crate::error::{ErrorCode, Refused, Result};
use crate::git::ci_gate::MergeReadiness;
use crate::git::runner::Git;
use crate::git::store::RepoState;
use serde_json::{json, Value};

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

/// Returns the goal's base commit from `records.base.output.base_commit`,
/// falling back to `records.pr_base.output.base_commit`, then `fallback`.
pub fn goal_base_commit<'a>(doc: &'a Value, fallback: &'a str) -> &'a str {
    let records = doc.get("records");
    let from_node = |node: &str| {
        records
            .and_then(|r| r.get(node))
            .and_then(|rec| rec.get("output"))
            .and_then(|o| o.get("base_commit"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    from_node("base")
        .or_else(|| from_node("pr_base"))
        .unwrap_or(fallback)
}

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
        "github.pr_publish" => pr_publish::run(ctx),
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

/// Builds a canonical open finding attached to `ctx.node:ctx.attempt`.
pub fn make_op_finding(
    ctx: &OpContext<'_>,
    suffix: &str,
    target: &str,
    text: impl Into<String>,
) -> Value {
    json!({
        "id": format!("{}:{}:{suffix}", ctx.node, ctx.attempt),
        "target": target,
        "target_fp": Value::Null,
        "target_attempt": Value::Null,
        "text": text.into(),
        "status": "open",
        "response": Value::Null,
        "rounds": 1,
        "upheld": false,
        "note": Value::Null,
    })
}

/// Returns the implementation commit SHA from `records.implement.output.code.commit`
/// or `eval.inputs.code.commit`, or refuses with `NotReady` if missing.
pub fn implement_code_commit<'a>(ctx: &'a OpContext<'_>) -> Result<&'a str> {
    ctx.doc["records"]["implement"]["output"]["code"]["commit"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ctx.eval
                .inputs
                .get("code")
                .and_then(|c| c.get("commit"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| Refused::new(ErrorCode::NotReady, "missing implement.code.commit"))
}

/// Maps `MergeReadiness` into `(ready, findings)` or returns `Refused` for `HeadMoved`/`TimedOut`.
pub fn readiness_outcome(
    ctx: &OpContext<'_>,
    pr_number: u64,
    readiness: MergeReadiness,
) -> Result<(bool, Vec<Value>)> {
    match readiness {
        MergeReadiness::Ready => Ok((true, Vec::new())),
        MergeReadiness::ChecksFailed(names) => {
            let text = format!("GitHub CI checks failed: {}", names.join(", "));
            Ok((
                false,
                vec![make_op_finding(ctx, "ci_failed", "implement", text)],
            ))
        }
        MergeReadiness::Conflicting => {
            let text = format!("GitHub PR #{pr_number} has merge conflicts");
            Ok((
                false,
                vec![make_op_finding(ctx, "pr_conflicting", "implement", text)],
            ))
        }
        MergeReadiness::HeadMoved { now } => Err(Refused::new(
            ErrorCode::Conflict,
            format!("pr head moved to {now}"),
        )),
        MergeReadiness::TimedOut => Err(Refused::new(
            ErrorCode::NotReady,
            format!("timed out waiting for PR #{pr_number} mergeability"),
        )),
    }
}
