//! RFC 9457 Problem Details responses for HTTP error handling.

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

pub const PROBLEM_JSON_CONTENT_TYPE: &str = "application/problem+json";

pub const PROBLEM_TYPE_INVALID_SIGNATURE: &str = "https://zzzzops.dev/problems/invalid-signature";
pub const PROBLEM_TYPE_INVALID_TOKEN: &str = "https://zzzzops.dev/problems/invalid-token";
pub const PROBLEM_TYPE_NOT_INSTALLED: &str = "https://zzzzops.dev/problems/not-installed";
pub const PROBLEM_TYPE_BAD_REQUEST: &str = "https://zzzzops.dev/problems/bad-request";
pub const PROBLEM_TYPE_UPSTREAM_ERROR: &str = "https://zzzzops.dev/problems/upstream-error";
pub const PROBLEM_TYPE_INTERNAL_ERROR: &str = "https://zzzzops.dev/problems/internal-error";

/// RFC 9457 Problem Details payload (`application/problem+json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
}

impl ProblemDetails {
    pub fn new(
        problem_type: impl Into<String>,
        title: impl Into<String>,
        status: StatusCode,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            problem_type: problem_type.into(),
            title: title.into(),
            status: status.as_u16(),
            detail: detail.into(),
        }
    }

    pub fn invalid_signature(detail: impl Into<String>) -> Self {
        Self::new(
            PROBLEM_TYPE_INVALID_SIGNATURE,
            "Invalid Webhook Signature",
            StatusCode::UNAUTHORIZED,
            detail,
        )
    }

    pub fn invalid_token(detail: impl Into<String>) -> Self {
        Self::new(
            PROBLEM_TYPE_INVALID_TOKEN,
            "Invalid OIDC Token",
            StatusCode::UNAUTHORIZED,
            detail,
        )
    }

    pub fn not_installed(repo: &str) -> Self {
        Self::new(
            PROBLEM_TYPE_NOT_INSTALLED,
            "GitHub App Not Installed",
            StatusCode::FORBIDDEN,
            format!("zzzzops GitHub App is not installed on repository '{repo}'"),
        )
    }

    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self::new(
            PROBLEM_TYPE_BAD_REQUEST,
            "Bad Request",
            StatusCode::BAD_REQUEST,
            detail,
        )
    }

    pub fn upstream_error(detail: impl Into<String>) -> Self {
        Self::new(
            PROBLEM_TYPE_UPSTREAM_ERROR,
            "Upstream Error",
            StatusCode::BAD_GATEWAY,
            detail,
        )
    }

    pub fn internal_error(detail: impl Into<String>) -> Self {
        Self::new(
            PROBLEM_TYPE_INTERNAL_ERROR,
            "Internal Server Error",
            StatusCode::INTERNAL_SERVER_ERROR,
            detail,
        )
    }
}

impl IntoResponse for ProblemDetails {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (
            status,
            [(header::CONTENT_TYPE, PROBLEM_JSON_CONTENT_TYPE)],
            Json(self),
        )
            .into_response()
    }
}
