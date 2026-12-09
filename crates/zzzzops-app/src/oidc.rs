//! GitHub Actions OIDC JWT verification (RS256 + cached JWKS) and `/token` exchange route.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{header, HeaderMap};
use axum::Json;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Deserializer};
use thiserror::Error;
use tokio::sync::RwLock;

use crate::github::{validate_repo_full_name, GitHubError, InstallationToken, TokenPermissions};
use crate::problem::ProblemDetails;
use crate::AppState;

pub const GITHUB_OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
pub const GITHUB_OIDC_JWKS_URL: &str =
    "https://token.actions.githubusercontent.com/.well-known/jwks";
pub const JWKS_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
pub const UNKNOWN_KID_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Error)]
pub enum JwksError {
    #[error("JWKS HTTP fetch failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("JWKS endpoint returned HTTP {0}")]
    HttpStatus(u16),
}

/// Injectable provider for fetching OIDC JSON Web Key Sets.
#[async_trait]
pub trait JwksProvider: Send + Sync {
    async fn fetch_jwks(&self) -> Result<JwkSet, JwksError>;
}

/// Live HTTP JWKS provider backed by `reqwest` (`rustls`).
pub struct HttpJwksProvider {
    client: reqwest::Client,
    url: String,
}

impl HttpJwksProvider {
    pub fn new(url: Option<String>) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .user_agent("zzzzops-app")
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            client,
            url: url.unwrap_or_else(|| GITHUB_OIDC_JWKS_URL.to_string()),
        })
    }
}

#[async_trait]
impl JwksProvider for HttpJwksProvider {
    async fn fetch_jwks(&self) -> Result<JwkSet, JwksError> {
        let resp = self.client.get(&self.url).send().await?;
        if !resp.status().is_success() {
            return Err(JwksError::HttpStatus(resp.status().as_u16()));
        }
        let jwks = resp.json::<JwkSet>().await?;
        Ok(jwks)
    }
}

/// Verified GitHub Actions OIDC claims required for installation token exchange.
#[derive(Debug, Clone, Deserialize)]
pub struct OidcClaims {
    pub iss: String,
    pub exp: u64,
    pub repository: String,
    #[serde(deserialize_with = "deserialize_u64_or_string")]
    pub repository_id: u64,
}

fn deserialize_u64_or_string<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrU64 {
        String(String),
        Number(u64),
    }

    match StringOrU64::deserialize(deserializer)? {
        StringOrU64::String(s) => s
            .parse::<u64>()
            .map_err(|_| serde::de::Error::custom(format!("invalid repository_id '{s}'"))),
        StringOrU64::Number(n) => Ok(n),
    }
}

#[derive(Debug, Error)]
pub enum OidcError {
    #[error("invalid OIDC JWT header: {0}")]
    InvalidHeader(String),
    #[error("OIDC JWT header must specify RS256 and a kid")]
    MissingKidOrAlg,
    #[error("unknown signing key id '{0}'")]
    UnknownKid(String),
    #[error("failed to load JWKS: {0}")]
    JwksFetch(#[from] JwksError),
    #[error("failed to construct decoding key from JWK: {0}")]
    InvalidJwk(String),
    #[error("OIDC token verification failed: {0}")]
    InvalidToken(String),
    #[error("invalid repository claim: {0}")]
    InvalidRepository(String),
}

struct CachedJwks {
    jwks: JwkSet,
    fetched_at: Instant,
}

#[derive(Default)]
struct JwksCacheState {
    entry: Option<CachedJwks>,
    last_unknown_kid_refresh: Option<Instant>,
}

/// Verifies GitHub Actions OIDC JWTs against a 1-hour cached JWKS.
pub struct OidcVerifier {
    provider: Arc<dyn JwksProvider>,
    expected_issuer: String,
    expected_audience: String,
    ttl: Duration,
    unknown_kid_cooldown: Duration,
    cache: RwLock<JwksCacheState>,
}

impl OidcVerifier {
    pub fn new(provider: Arc<dyn JwksProvider>, expected_audience: String) -> Self {
        Self {
            provider,
            expected_issuer: GITHUB_OIDC_ISSUER.to_string(),
            expected_audience,
            ttl: JWKS_CACHE_TTL,
            unknown_kid_cooldown: UNKNOWN_KID_REFRESH_COOLDOWN,
            cache: RwLock::new(JwksCacheState::default()),
        }
    }

    pub async fn verify(&self, token: &str) -> Result<OidcClaims, OidcError> {
        let header = jsonwebtoken::decode_header(token)
            .map_err(|err| OidcError::InvalidHeader(err.to_string()))?;
        if header.alg != Algorithm::RS256 {
            return Err(OidcError::MissingKidOrAlg);
        }
        let kid = header.kid.ok_or(OidcError::MissingKidOrAlg)?;

        let decoding_key = self.resolve_decoding_key(&kid).await?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.set_issuer(&[&self.expected_issuer]);
        validation.set_audience(&[&self.expected_audience]);
        validation.validate_exp = true;
        validation.leeway = 0;

        let token_data = jsonwebtoken::decode::<OidcClaims>(token, &decoding_key, &validation)
            .map_err(|err| OidcError::InvalidToken(err.to_string()))?;

        validate_repo_full_name(&token_data.claims.repository)
            .map_err(|err| OidcError::InvalidRepository(err.to_string()))?;

        Ok(token_data.claims)
    }

    async fn resolve_decoding_key(&self, kid: &str) -> Result<DecodingKey, OidcError> {
        // 1. Check fresh cache without forcing a refetch.
        let (cached_jwk, cache_is_fresh, in_unknown_kid_cooldown) = {
            let guard = self.cache.read().await;
            let cache_is_fresh = matches!(
                guard.entry.as_ref(),
                Some(entry) if entry.fetched_at.elapsed() < self.ttl
            );
            let cached_jwk = if cache_is_fresh {
                guard
                    .entry
                    .as_ref()
                    .and_then(|entry| entry.jwks.find(kid).cloned())
            } else {
                None
            };
            let in_cooldown = matches!(
                guard.last_unknown_kid_refresh,
                Some(last) if last.elapsed() < self.unknown_kid_cooldown
            );
            (cached_jwk, cache_is_fresh, in_cooldown)
        };

        if let Some(jwk) = cached_jwk {
            return DecodingKey::from_jwk(&jwk)
                .map_err(|err| OidcError::InvalidJwk(err.to_string()));
        }

        // 2. If cache is still fresh and we already refreshed for an unknown kid recently,
        // skip outbound fetch to prevent cache-busting fetch amplification.
        if cache_is_fresh && in_unknown_kid_cooldown {
            return Err(OidcError::UnknownKid(kid.to_string()));
        }

        // 3. Cache miss/expired OR unknown kid outside cooldown -> refetch JWKS once.
        let fresh_jwks = self.provider.fetch_jwks().await?;
        let found = fresh_jwks.find(kid).cloned();
        let now = Instant::now();
        {
            let mut guard = self.cache.write().await;
            guard.entry = Some(CachedJwks {
                jwks: fresh_jwks,
                fetched_at: now,
            });
            if cache_is_fresh {
                guard.last_unknown_kid_refresh = Some(now);
            }
        }

        let jwk = found.ok_or_else(|| OidcError::UnknownKid(kid.to_string()))?;
        DecodingKey::from_jwk(&jwk).map_err(|err| OidcError::InvalidJwk(err.to_string()))
    }
}

/// Axum handler for `POST /token`.
pub async fn handle_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<InstallationToken>, ProblemDetails> {
    let raw_auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ProblemDetails::invalid_token("missing Authorization header"))?;

    let jwt = raw_auth
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ProblemDetails::invalid_token("Authorization header must use Bearer scheme")
        })?;

    let claims = state.oidc.verify(jwt).await.map_err(|err| match err {
        OidcError::JwksFetch(e) => {
            eprintln!("oidc: JWKS fetch error: {e}");
            ProblemDetails::upstream_error("failed to fetch GitHub Actions OIDC JWKS")
        }
        other => ProblemDetails::invalid_token(other.to_string()),
    })?;

    let installation_id = state
        .github
        .installation_for_repo(&claims.repository)
        .await
        .map_err(|err| map_github_error(&claims.repository, err))?;

    let permissions = TokenPermissions::runner();
    let token = state
        .github
        .mint_token(installation_id, claims.repository_id, &permissions)
        .await
        .map_err(|err| map_github_error(&claims.repository, err))?;

    Ok(Json(token))
}

fn map_github_error(repo: &str, err: GitHubError) -> ProblemDetails {
    match err {
        GitHubError::NotInstalled(_) => ProblemDetails::not_installed(repo),
        GitHubError::InvalidRepository(r) => {
            ProblemDetails::bad_request(format!("invalid repository claim '{r}'"))
        }
        GitHubError::InvalidPath(p) => {
            ProblemDetails::bad_request(format!("invalid path '{p}'"))
        }
        GitHubError::InvalidPrivateKey(_) | GitHubError::JwtSign(_) => {
            eprintln!("github: app signing error: {err}");
            ProblemDetails::internal_error("failed to authenticate as GitHub App")
        }
        GitHubError::Transport(_) | GitHubError::Api { .. } => {
            eprintln!("github: upstream API error: {err}");
            ProblemDetails::upstream_error("GitHub API request failed")
        }
    }
}
