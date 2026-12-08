//! Error codes, structured refusals, and SPEC §3.17 exit-code mapping.

use serde_json::{json, Value};
use std::fmt;

/// All canonical refusal codes from SPEC §3.17.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    Usage,
    Validation,
    NotFound,
    NotReady,
    Independence,
    WorkspaceBusy,
    Capacity,
    BudgetExceeded,
    CrashLoop,
    MassExpiry,
    GoalHeld,
    GoalClosed,
    LeaseHeld,
    DirtyWorktree,
    SyncRefused,
    TestFreeze,
    CheckpointRequired,
    GoalChanged,
    FpMismatch,
    GoalRewritten,
    GoalDeleted,
    TooLarge,
    WrongIntegrationBranch,
    EngineTooOld,
    EngineBug,
    OpError,
    Environment,
    Conflict,
    CommitSubject,
    TestCommitType,
    PreviewStale,
    Remote,
    PushRefused,
    ClaimLost,
    Superseded,
    Contention,
    PolicyBranch,
    PolicyInvalid,
    NotBootstrapped,
    LegacyPolicy,
}

impl ErrorCode {
    /// Wire string identifier used in JSON error envelopes.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::Validation => "validation",
            Self::NotFound => "not_found",
            Self::NotReady => "not_ready",
            Self::Independence => "independence",
            Self::WorkspaceBusy => "workspace_busy",
            Self::Capacity => "capacity",
            Self::BudgetExceeded => "budget_exceeded",
            Self::CrashLoop => "crash_loop",
            Self::MassExpiry => "mass_expiry",
            Self::GoalHeld => "goal_held",
            Self::GoalClosed => "goal_closed",
            Self::LeaseHeld => "lease_held",
            Self::DirtyWorktree => "dirty_worktree",
            Self::SyncRefused => "sync_refused",
            Self::TestFreeze => "test_freeze",
            Self::CheckpointRequired => "checkpoint_required",
            Self::GoalChanged => "goal_changed",
            Self::FpMismatch => "fp_mismatch",
            Self::GoalRewritten => "goal_rewritten",
            Self::GoalDeleted => "goal_deleted",
            Self::TooLarge => "too_large",
            Self::WrongIntegrationBranch => "wrong_integration_branch",
            Self::EngineTooOld => "engine_too_old",
            Self::EngineBug => "engine_bug",
            Self::OpError => "op_error",
            Self::Environment => "environment",
            Self::Conflict => "conflict",
            Self::CommitSubject => "commit_subject",
            Self::TestCommitType => "test_commit_type",
            Self::PreviewStale => "preview_stale",
            Self::Remote => "remote",
            Self::PushRefused => "push_refused",
            Self::ClaimLost => "claim_lost",
            Self::Superseded => "superseded",
            Self::Contention => "contention",
            Self::PolicyBranch => "policy_branch",
            Self::PolicyInvalid => "policy_invalid",
            Self::NotBootstrapped => "not_bootstrapped",
            Self::LegacyPolicy => "legacy_policy",
        }
    }

    /// Exit code required by SPEC §3.17 (1 = refused, 2 = remote, 3 = race, 4 = policy).
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Remote | Self::PushRefused => 2,
            Self::ClaimLost | Self::Superseded | Self::Contention => 3,
            Self::PolicyBranch
            | Self::PolicyInvalid
            | Self::NotBootstrapped
            | Self::LegacyPolicy => 4,
            _ => 1,
        }
    }
}

/// Structured refusal carrying machine-readable details and remediation hint.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct Refused {
    pub code: ErrorCode,
    pub message: String,
    pub hint: Option<String>,
    pub details: Value,
}

impl Refused {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let msg = message.into();
        let final_msg = if msg.is_empty() {
            code.as_str().to_string()
        } else {
            msg
        };
        Self {
            code,
            message: final_msg,
            hint: None,
            details: Value::Object(Default::default()),
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    pub fn exit_code(&self) -> i32 {
        self.code.exit_code()
    }

    pub fn envelope(&self, coordinator: Option<Value>) -> Value {
        let mut err = serde_json::Map::new();
        err.insert("code".into(), Value::String(self.code.as_str().into()));
        err.insert("message".into(), Value::String(self.message.clone()));
        err.insert("details".into(), self.details.clone());
        if let Some(hint) = &self.hint {
            err.insert("hint".into(), Value::String(hint.clone()));
        }
        json!({
            "ok": false,
            "error": Value::Object(err),
            "coordinator": coordinator.unwrap_or_else(|| json!({}))
        })
    }
}

/// Internal invariant or subprocess failure distinct from structured user refusals.
#[derive(Debug, thiserror::Error)]
#[error("engine internal error: {0}")]
pub struct EngineError(pub String);

impl From<EngineError> for Refused {
    fn from(value: EngineError) -> Self {
        Self::new(ErrorCode::EngineBug, value.0)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub type Result<T> = std::result::Result<T, Refused>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_spec() {
        assert_eq!(ErrorCode::Validation.exit_code(), 1);
        assert_eq!(ErrorCode::TooLarge.exit_code(), 1);
        assert_eq!(ErrorCode::Remote.exit_code(), 2);
        assert_eq!(ErrorCode::PushRefused.exit_code(), 2);
        assert_eq!(ErrorCode::ClaimLost.exit_code(), 3);
        assert_eq!(ErrorCode::Contention.exit_code(), 3);
        assert_eq!(ErrorCode::PolicyBranch.exit_code(), 4);
        assert_eq!(ErrorCode::LegacyPolicy.exit_code(), 4);
    }

    #[test]
    fn envelope_formats_hint_and_details() {
        let err = Refused::new(ErrorCode::FpMismatch, "stale question")
            .with_hint("re-run next")
            .with_details(json!({"expected": "v1:abc"}));
        let env = err.envelope(None);
        assert_eq!(env["ok"], false);
        assert_eq!(env["error"]["code"], "fp_mismatch");
        assert_eq!(env["error"]["hint"], "re-run next");
        assert_eq!(env["error"]["details"]["expected"], "v1:abc");
    }
}
