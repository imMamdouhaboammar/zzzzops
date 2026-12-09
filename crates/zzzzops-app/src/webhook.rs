//! GitHub webhook HMAC-SHA256 verification, bounded delivery deduplication, and event dispatch.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;

use crate::github::GitHubApi;
use crate::onboarding::{onboard, OnboardOutcome, OnboardingStore};
use crate::problem::ProblemDetails;
use crate::AppState;

type HmacSha256 = Hmac<Sha256>;

pub const MAX_DELIVERY_ENTRIES: usize = 10_000;
pub const DELIVERY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Webhook events routed to Task 8 onboarding handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookEvent {
    InstallationCreated {
        installation_id: u64,
        repositories: Vec<String>,
    },
    InstallationRepositoriesAdded {
        installation_id: u64,
        repositories: Vec<String>,
    },
}

/// Injectable dispatcher invoked for `installation.created` and `installation_repositories.added`.
#[async_trait]
pub trait WebhookDispatcher: Send + Sync {
    async fn dispatch(&self, event: WebhookEvent);
}

/// Default dispatcher that logs received onboarding events to stderr without calling GitHub.
pub struct LoggingWebhookDispatcher;

#[async_trait]
impl WebhookDispatcher for LoggingWebhookDispatcher {
    async fn dispatch(&self, event: WebhookEvent) {
        match event {
            WebhookEvent::InstallationCreated {
                installation_id,
                repositories,
            } => {
                eprintln!(
                    "webhook: installation.created installation_id={installation_id} repos={}",
                    repositories.len()
                );
            }
            WebhookEvent::InstallationRepositoriesAdded {
                installation_id,
                repositories,
            } => {
                eprintln!(
                    "webhook: installation_repositories.added installation_id={installation_id} repos={}",
                    repositories.len()
                );
            }
        }
    }
}

/// Live webhook dispatcher that triggers repository onboarding for newly installed repositories.
pub struct OnboardingWebhookDispatcher {
    github: Arc<dyn GitHubApi>,
    store: Arc<OnboardingStore>,
    background: bool,
}

impl OnboardingWebhookDispatcher {
    pub fn new(github: Arc<dyn GitHubApi>, store: Arc<OnboardingStore>) -> Self {
        Self {
            github,
            store,
            background: false,
        }
    }

    /// Spawn onboarding work in detached background tasks so `POST /webhook` returns within GitHub's 10s timeout.
    pub fn new_background(github: Arc<dyn GitHubApi>, store: Arc<OnboardingStore>) -> Self {
        Self {
            github,
            store,
            background: true,
        }
    }
}

async fn run_onboarding_repo(
    github: Arc<dyn GitHubApi>,
    store: Arc<OnboardingStore>,
    installation_id: u64,
    repo: String,
) {
    match onboard(github.as_ref(), &repo).await {
        Ok(OnboardOutcome::Opened(url)) => {
            eprintln!(
                "onboarding: opened PR for {repo} (installation_id={installation_id}): {url}"
            );
            store.record(installation_id, repo, url);
        }
        Ok(OnboardOutcome::AlreadyConfigured) => {
            eprintln!("onboarding: skipped {repo} (already configured)");
        }
        Ok(OnboardOutcome::AlreadyPending) => {
            eprintln!("onboarding: skipped {repo} (onboarding branch already pending)");
        }
        Err(err) => {
            eprintln!("onboarding: failed for {repo} (installation_id={installation_id}): {err}");
        }
    }
}

#[async_trait]
impl WebhookDispatcher for OnboardingWebhookDispatcher {
    async fn dispatch(&self, event: WebhookEvent) {
        let (event_name, installation_id, repositories) = match event {
            WebhookEvent::InstallationCreated {
                installation_id,
                repositories,
            } => ("installation.created", installation_id, repositories),
            WebhookEvent::InstallationRepositoriesAdded {
                installation_id,
                repositories,
            } => (
                "installation_repositories.added",
                installation_id,
                repositories,
            ),
        };

        eprintln!(
            "webhook: {event_name} installation_id={installation_id} repos={}",
            repositories.len()
        );

        if self.background {
            for repo in repositories {
                let github = self.github.clone();
                let store = self.store.clone();
                tokio::spawn(async move {
                    run_onboarding_repo(github, store, installation_id, repo).await;
                });
            }
            return;
        }

        let mut tasks = tokio::task::JoinSet::new();
        for repo in repositories {
            let github = self.github.clone();
            let store = self.store.clone();
            tasks.spawn(async move {
                run_onboarding_repo(github, store, installation_id, repo).await;
            });
        }

        while let Some(res) = tasks.join_next().await {
            if let Err(err) = res {
                eprintln!("onboarding: worker task panicked: {err}");
            }
        }
    }
}

/// Constant-time HMAC-SHA256 verification for GitHub's `X-Hub-Signature-256` header.
pub fn verify_signature(secret: &str, body: &[u8], signature_header: &str) -> bool {
    let Some(hex_digest) = signature_header.strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_digest) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&provided).is_ok()
}

/// Bounded in-memory deduplication set for `X-GitHub-Delivery` headers.
pub struct DeliveryCache {
    max_entries: usize,
    ttl: Duration,
    inner: Mutex<DeliveryCacheInner>,
}

struct DeliveryCacheInner {
    seen: HashMap<String, Instant>,
    order: VecDeque<(String, Instant)>,
}

impl DeliveryCache {
    pub fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            max_entries,
            ttl,
            inner: Mutex::new(DeliveryCacheInner {
                seen: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    /// Record a delivery ID. Returns `true` if already seen within TTL (duplicate), `false` if new.
    pub fn check_and_insert(&self, delivery_id: &str) -> bool {
        self.check_and_insert_at(delivery_id, Instant::now())
    }

    pub(crate) fn check_and_insert_at(&self, delivery_id: &str, now: Instant) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Evict expired entries from the front of the FIFO queue.
        while let Some((oldest_id, ts)) = inner.order.front() {
            if now.saturating_duration_since(*ts) >= self.ttl {
                let oldest_id = oldest_id.clone();
                let ts = *ts;
                inner.order.pop_front();
                if inner.seen.get(&oldest_id) == Some(&ts) {
                    inner.seen.remove(&oldest_id);
                }
            } else {
                break;
            }
        }

        if let Some(&seen_at) = inner.seen.get(delivery_id) {
            if now.saturating_duration_since(seen_at) < self.ttl {
                return true;
            }
            inner.seen.remove(delivery_id);
        }

        // Enforce strict capacity bound by evicting oldest entries first.
        while inner.seen.len() >= self.max_entries {
            if let Some((oldest_id, ts)) = inner.order.pop_front() {
                if inner.seen.get(&oldest_id) == Some(&ts) {
                    inner.seen.remove(&oldest_id);
                }
            } else {
                inner.seen.clear();
                break;
            }
        }

        if self.max_entries > 0 {
            let id = delivery_id.to_string();
            inner.seen.insert(id.clone(), now);
            inner.order.push_back((id, now));
        }

        false
    }
}

impl Default for DeliveryCache {
    fn default() -> Self {
        Self::new(MAX_DELIVERY_ENTRIES, DELIVERY_TTL)
    }
}

#[derive(Deserialize)]
struct WebhookPayload {
    action: Option<String>,
    installation: Option<InstallationRef>,
    #[serde(default)]
    repositories: Vec<RepoRef>,
    #[serde(default)]
    repositories_added: Vec<RepoRef>,
}

#[derive(Deserialize)]
struct InstallationRef {
    id: u64,
}

#[derive(Deserialize)]
struct RepoRef {
    full_name: String,
}

/// Axum handler for `POST /webhook`.
pub async fn handle_webhook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ProblemDetails> {
    let sig_header = headers
        .get("X-Hub-Signature-256")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ProblemDetails::invalid_signature("missing X-Hub-Signature-256 header"))?;

    if !verify_signature(&state.webhook_secret, &body, sig_header) {
        return Err(ProblemDetails::invalid_signature(
            "X-Hub-Signature-256 verification failed",
        ));
    }

    if let Some(delivery_id) = headers
        .get("X-GitHub-Delivery")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
    {
        if state.deliveries.check_and_insert(delivery_id) {
            return Ok((StatusCode::OK, Json(json!({ "duplicate": true }))).into_response());
        }
    }

    let event_name = headers
        .get("X-GitHub-Event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    match event_name {
        "installation" => {
            let payload: WebhookPayload = serde_json::from_slice(&body).map_err(|err| {
                ProblemDetails::bad_request(format!("invalid installation payload JSON: {err}"))
            })?;
            if payload.action.as_deref() == Some("created") {
                let installation_id = payload
                    .installation
                    .map(|i| i.id)
                    .ok_or_else(|| ProblemDetails::bad_request("missing installation.id"))?;
                let repositories = payload
                    .repositories
                    .into_iter()
                    .map(|r| r.full_name)
                    .collect();
                state
                    .dispatcher
                    .dispatch(WebhookEvent::InstallationCreated {
                        installation_id,
                        repositories,
                    })
                    .await;
                return Ok(
                    (StatusCode::ACCEPTED, Json(json!({ "dispatched": true }))).into_response()
                );
            }
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        "installation_repositories" => {
            let payload: WebhookPayload = serde_json::from_slice(&body).map_err(|err| {
                ProblemDetails::bad_request(format!(
                    "invalid installation_repositories payload JSON: {err}"
                ))
            })?;
            if payload.action.as_deref() == Some("added") {
                let installation_id = payload
                    .installation
                    .map(|i| i.id)
                    .ok_or_else(|| ProblemDetails::bad_request("missing installation.id"))?;
                let repositories = payload
                    .repositories_added
                    .into_iter()
                    .map(|r| r.full_name)
                    .collect();
                state
                    .dispatcher
                    .dispatch(WebhookEvent::InstallationRepositoriesAdded {
                        installation_id,
                        repositories,
                    })
                    .await;
                return Ok(
                    (StatusCode::ACCEPTED, Json(json!({ "dispatched": true }))).into_response()
                );
            }
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_cache_respects_ttl_and_capacity_bound() {
        let ttl = Duration::from_secs(60);
        let cache = DeliveryCache::new(2, ttl);
        let t0 = Instant::now();

        assert!(!cache.check_and_insert_at("d1", t0));
        assert!(cache.check_and_insert_at("d1", t0 + Duration::from_secs(10)));
        assert!(!cache.check_and_insert_at("d2", t0 + Duration::from_secs(10)));
        // Capacity 2: inserting d3 evicts d1.
        assert!(!cache.check_and_insert_at("d3", t0 + Duration::from_secs(20)));
        assert!(!cache.check_and_insert_at("d1", t0 + Duration::from_secs(20)));
        // After TTL expires, previously seen entries are no longer considered duplicates.
        assert!(!cache.check_and_insert_at("d3", t0 + Duration::from_secs(100)));
    }

    #[test]
    fn verify_signature_rejects_malformed_and_wrong_hmac() {
        let secret = "top-secret";
        let body = b"hello world";

        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        let valid = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));

        assert!(verify_signature(secret, body, &valid));
        assert!(!verify_signature(secret, b"tampered", &valid));
        assert!(!verify_signature(secret, body, "sha1=deadbeef"));
        assert!(!verify_signature(secret, body, "sha256=not-hex"));
    }
}
