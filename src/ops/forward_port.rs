//! `git.forward_prepare` and `git.forward_finish` maintenance forward-port operations.

use crate::error::Result;
use crate::ops::{OpContext, OpOutcome};
use serde_json::{json, Value};

pub fn run_prepare(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let flow = ctx.doc.get("flow").cloned().unwrap_or(Value::Null);
    Ok(OpOutcome {
        ok: true,
        output: json!({
            "evidence": {
                "source": flow.get("from").cloned().unwrap_or(Value::Null),
                "destination": flow.get("to").cloned().unwrap_or(Value::Null),
                "integration_tip": ctx.state.integration_tip,
            }
        }),
        findings: Vec::new(),
    })
}

pub fn run_finish(ctx: &OpContext<'_>) -> Result<OpOutcome> {
    let ev = ctx.eval.inputs["evidence"].clone();
    Ok(OpOutcome {
        ok: true,
        output: json!({
            "result": {
                "completed": true,
                "evidence": ev,
            }
        }),
        findings: Vec::new(),
    })
}
