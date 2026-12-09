//! zzzzops GitHub App gateway crate: webhook verification and OIDC token exchange.

pub mod config;
pub mod github;
pub mod oidc;
pub mod problem;
pub mod webhook;

use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::github::GitHubApi;
use crate::oidc::OidcVerifier;
use crate::webhook::{DeliveryCache, WebhookDispatcher};

/// Shared gateway state injected into axum route handlers.
pub struct AppState {
    pub webhook_secret: String,
    pub deliveries: DeliveryCache,
    pub oidc: OidcVerifier,
    pub github: Arc<dyn GitHubApi>,
    pub dispatcher: Arc<dyn WebhookDispatcher>,
}

impl AppState {
    pub fn new(
        webhook_secret: String,
        oidc: OidcVerifier,
        github: Arc<dyn GitHubApi>,
        dispatcher: Arc<dyn WebhookDispatcher>,
    ) -> Self {
        Self {
            webhook_secret,
            deliveries: DeliveryCache::default(),
            oidc,
            github,
            dispatcher,
        }
    }
}

/// Build the gateway HTTP router.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(handle_health))
        .route("/webhook", post(webhook::handle_webhook))
        .route("/token", post(oidc::handle_token))
        .with_state(state)
}

async fn handle_health() -> Json<Value> {
    Json(json!({ "ok": true }))
}
