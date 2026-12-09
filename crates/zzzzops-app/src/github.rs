//! GitHub App REST API client, App JWT signing, and injectable `GitHubApi` trait.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Fine-grained installation token permissions map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPermissions(pub BTreeMap<String, String>);

impl TokenPermissions {
    /// Minimal runner permissions minted by `POST /token`.
    /// Deliberately excludes `workflows` so CI agents can never edit `.github/workflows`.
    pub fn runner() -> Self {
        let mut map = BTreeMap::new();
        map.insert("contents".to_string(), "write".to_string());
        map.insert("pull_requests".to_string(), "write".to_string());
        map.insert("issues".to_string(), "write".to_string());
        map.insert("checks".to_string(), "read".to_string());
        Self(map)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }
}

/// Installation access token returned by GitHub's `/access_tokens` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallationToken {
    pub token: String,
    pub expires_at: String,
}

#[derive(Debug, Error)]
pub enum GitHubError {
    #[error("GitHub App is not installed on repository '{0}'")]
    NotInstalled(String),
    #[error("invalid repository identifier '{0}'")]
    InvalidRepository(String),
    #[error("invalid GitHub App private key: {0}")]
    InvalidPrivateKey(String),
    #[error("failed to sign GitHub App JWT: {0}")]
    JwtSign(String),
    #[error("GitHub API request failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("GitHub API returned HTTP {status}: {message}")]
    Api { status: u16, message: String },
}

/// Injectable boundary for GitHub App API operations.
#[async_trait]
pub trait GitHubApi: Send + Sync {
    async fn installation_for_repo(&self, repo: &str) -> Result<u64, GitHubError>;
    async fn mint_token(
        &self,
        installation_id: u64,
        repository_id: u64,
        permissions: &TokenPermissions,
    ) -> Result<InstallationToken, GitHubError>;
}

#[derive(Debug, Serialize, Deserialize)]
struct AppJwtClaims {
    iat: u64,
    exp: u64,
    iss: String,
}

/// Sign a GitHub App JWT (`RS256`, `iat = now - 60`, `exp = now + 540`, `iss = app_id`).
pub fn sign_app_jwt(
    app_id: &str,
    encoding_key: &EncodingKey,
    now_epoch_secs: u64,
) -> Result<String, GitHubError> {
    let claims = AppJwtClaims {
        iat: now_epoch_secs.saturating_sub(60),
        exp: now_epoch_secs + 540,
        iss: app_id.to_string(),
    };
    jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, encoding_key)
        .map_err(|err| GitHubError::JwtSign(err.to_string()))
}

/// Validate `owner/repo` syntax before interpolating into GitHub API URLs.
pub fn validate_repo_full_name(repo: &str) -> Result<(&str, &str), GitHubError> {
    let mut parts = repo.split('/');
    let owner = parts.next().unwrap_or("");
    let name = parts.next().unwrap_or("");
    if parts.next().is_some()
        || !is_valid_segment(owner)
        || !is_valid_segment(name)
    {
        return Err(GitHubError::InvalidRepository(repo.to_string()));
    }
    Ok((owner, name))
}

fn is_valid_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Live GitHub REST API implementation backed by `reqwest` (`rustls`).
pub struct ReqwestGitHubApi {
    client: reqwest::Client,
    base_url: String,
    app_id: String,
    encoding_key: EncodingKey,
}

impl ReqwestGitHubApi {
    pub fn new(
        app_id: String,
        private_key_pem: &str,
        base_url: Option<String>,
    ) -> Result<Self, GitHubError> {
        let encoding_key = EncodingKey::from_rsa_pem(private_key_pem.as_bytes())
            .map_err(|err| GitHubError::InvalidPrivateKey(err.to_string()))?;
        let client = reqwest::Client::builder()
            .user_agent("zzzzops-app")
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            client,
            base_url: base_url
                .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE.to_string())
                .trim_end_matches('/')
                .to_string(),
            app_id,
            encoding_key,
        })
    }

    fn app_jwt(&self) -> Result<String, GitHubError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| GitHubError::JwtSign(err.to_string()))?
            .as_secs();
        sign_app_jwt(&self.app_id, &self.encoding_key, now)
    }
}

#[derive(Deserialize)]
struct InstallationResponse {
    id: u64,
}

#[derive(Serialize)]
struct AccessTokenRequest<'a> {
    repository_ids: [u64; 1],
    permissions: &'a TokenPermissions,
}

#[async_trait]
impl GitHubApi for ReqwestGitHubApi {
    async fn installation_for_repo(&self, repo: &str) -> Result<u64, GitHubError> {
        let (owner, name) = validate_repo_full_name(repo)?;
        let jwt = self.app_jwt()?;
        let url = format!("{}/repos/{owner}/{name}/installation", self.base_url);

        let resp = self
            .client
            .get(&url)
            .bearer_auth(&jwt)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(GitHubError::NotInstalled(repo.to_string()));
        }
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }

        let body: InstallationResponse = resp.json().await?;
        Ok(body.id)
    }

    async fn mint_token(
        &self,
        installation_id: u64,
        repository_id: u64,
        permissions: &TokenPermissions,
    ) -> Result<InstallationToken, GitHubError> {
        let jwt = self.app_jwt()?;
        let url = format!(
            "{}/app/installations/{installation_id}/access_tokens",
            self.base_url
        );

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&jwt)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .json(&AccessTokenRequest {
                repository_ids: [repository_id],
                permissions,
            })
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Err(GitHubError::NotInstalled(format!(
                "installation {installation_id} / repo_id {repository_id}"
            )));
        }
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }

        let token: InstallationToken = resp.json().await?;
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{DecodingKey, Validation};
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
    use rsa::PrivateKey;

    #[test]
    fn runner_permissions_never_include_workflows() {
        let perms = TokenPermissions::runner();
        assert_eq!(perms.get("contents"), Some("write"));
        assert_eq!(perms.get("pull_requests"), Some("write"));
        assert_eq!(perms.get("issues"), Some("write"));
        assert_eq!(perms.get("checks"), Some("read"));
        assert!(!perms.contains_key("workflows"));
    }

    #[test]
    fn sign_app_jwt_uses_rs256_and_expected_window() {
        let mut rng = rand::rng();
        let priv_key = PrivateKey::new(&mut rng, 2048).expect("generate rsa key");
        let priv_pem = priv_key.to_pkcs8_pem(LineEnding::LF).expect("encode priv pem");
        let pub_pem = priv_key
            .to_public_key()
            .to_public_key_pem(LineEnding::LF)
            .expect("encode pub pem");

        let enc = EncodingKey::from_rsa_pem(priv_pem.as_bytes()).unwrap();
        let dec = DecodingKey::from_rsa_pem(pub_pem.as_bytes()).unwrap();

        let now = 1_800_000_000u64;
        let token = sign_app_jwt("98765", &enc, now).expect("sign app jwt");

        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.alg, Algorithm::RS256);

        let mut validation = Validation::new(Algorithm::RS256);
        validation.validate_exp = false;
        let data = jsonwebtoken::decode::<AppJwtClaims>(&token, &dec, &validation).unwrap();
        assert_eq!(data.claims.iss, "98765");
        assert_eq!(data.claims.iat, now - 60);
        assert_eq!(data.claims.exp, now + 540);
    }

    #[test]
    fn validate_repo_full_name_rejects_traversal() {
        assert!(validate_repo_full_name("acme/widget.rs").is_ok());
        assert!(validate_repo_full_name("../etc/passwd").is_err());
        assert!(validate_repo_full_name("acme/repo/extra").is_err());
        assert!(validate_repo_full_name("acme/repo?foo=1").is_err());
        assert!(validate_repo_full_name("noslash").is_err());
    }
}
