//! zzzzops GitHub App gateway crate: webhook verification, OIDC token exchange, onboarding, and setup page.

pub mod config;
pub mod github;
pub mod oidc;
pub mod onboarding;
pub mod problem;
pub mod setup;
pub mod webhook;

use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::github::GitHubApi;
use crate::oidc::OidcVerifier;
use crate::onboarding::OnboardingStore;
use crate::webhook::{DeliveryCache, OnboardingWebhookDispatcher, WebhookDispatcher};

/// Shared gateway state injected into axum route handlers.
pub struct AppState {
    pub webhook_secret: String,
    pub deliveries: DeliveryCache,
    pub oidc: OidcVerifier,
    pub github: Arc<dyn GitHubApi>,
    pub dispatcher: Arc<dyn WebhookDispatcher>,
    pub onboarding: Arc<OnboardingStore>,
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
            onboarding: Arc::new(OnboardingStore::default()),
        }
    }

    /// Construct gateway state wired with the live onboarding webhook dispatcher (inline, for tests).
    pub fn with_live_onboarding(
        webhook_secret: String,
        oidc: OidcVerifier,
        github: Arc<dyn GitHubApi>,
    ) -> Self {
        let onboarding = Arc::new(OnboardingStore::default());
        let dispatcher: Arc<dyn WebhookDispatcher> = Arc::new(OnboardingWebhookDispatcher::new(
            github.clone(),
            onboarding.clone(),
        ));
        Self {
            webhook_secret,
            deliveries: DeliveryCache::default(),
            oidc,
            github,
            dispatcher,
            onboarding,
        }
    }

    /// Construct gateway state wired with detached background onboarding so webhooks never hit GitHub's 10s timeout.
    pub fn with_background_onboarding(
        webhook_secret: String,
        oidc: OidcVerifier,
        github: Arc<dyn GitHubApi>,
    ) -> Self {
        let onboarding = Arc::new(OnboardingStore::default());
        let dispatcher: Arc<dyn WebhookDispatcher> = Arc::new(
            OnboardingWebhookDispatcher::new_background(github.clone(), onboarding.clone()),
        );
        Self {
            webhook_secret,
            deliveries: DeliveryCache::default(),
            oidc,
            github,
            dispatcher,
            onboarding,
        }
    }
}

/// Build the gateway HTTP router.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(setup::handle_index))
        .route("/health", get(handle_health))
        .route("/webhook", post(webhook::handle_webhook))
        .route("/token", post(oidc::handle_token))
        .route("/setup", get(setup::handle_setup))
        .with_state(state)
}

async fn handle_health() -> Json<Value> {
    Json(json!({ "ok": true }))
}
