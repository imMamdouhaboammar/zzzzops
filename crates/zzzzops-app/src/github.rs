//! GitHub App REST API client, App JWT signing, and injectable `GitHubApi` trait.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const ONBOARDING_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
const ONBOARDING_BRANCH_NAME: &str = "zzzzops/onboarding";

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

    /// Onboarding permissions used internally to open the initial setup PR.
    /// Includes `workflows: write` so `.github/workflows/zzzzops.yml` can be committed.
    /// Never returned by `POST /token`.
    pub fn onboarding() -> Self {
        let mut map = BTreeMap::new();
        map.insert("contents".to_string(), "write".to_string());
        map.insert("pull_requests".to_string(), "write".to_string());
        map.insert("workflows".to_string(), "write".to_string());
        Self(map)
    }

    /// Minimal read-only permissions for discovering open onboarding PRs on `/setup`.
    pub fn setup_lookup() -> Self {
        let mut map = BTreeMap::new();
        map.insert("metadata".to_string(), "read".to_string());
        map.insert("pull_requests".to_string(), "read".to_string());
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

/// Outcome of creating a repository branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateBranchOutcome {
    Created,
    AlreadyExists,
}

/// An open onboarding pull request associated with an installation repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingPr {
    pub repo: String,
    pub url: String,
}

#[derive(Debug, Error)]
pub enum GitHubError {
    #[error("GitHub App is not installed on repository '{0}'")]
    NotInstalled(String),
    #[error("invalid repository identifier '{0}'")]
    InvalidRepository(String),
    #[error("invalid GitHub path or ref '{0}'")]
    InvalidPath(String),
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

    async fn default_branch(&self, repo: &str) -> Result<String, GitHubError>;
    async fn file_exists(&self, repo: &str, branch: &str, path: &str) -> Result<bool, GitHubError>;
    async fn create_branch(
        &self,
        repo: &str,
        branch: &str,
        from_branch: &str,
    ) -> Result<CreateBranchOutcome, GitHubError>;
    async fn put_file(
        &self,
        repo: &str,
        branch: &str,
        path: &str,
        content: &str,
        message: &str,
    ) -> Result<(), GitHubError>;
    async fn open_pr(
        &self,
        repo: &str,
        title: &str,
        head: &str,
        base: &str,
        body: &str,
    ) -> Result<String, GitHubError>;

    async fn installation_onboarding_prs(
        &self,
        _installation_id: u64,
    ) -> Result<Vec<OnboardingPr>, GitHubError> {
        Ok(Vec::new())
    }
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
    if parts.next().is_some() || !is_valid_segment(owner) || !is_valid_segment(name) {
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

fn validate_relative_path(raw: &str) -> Result<&str, GitHubError> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains(['?', '#', '\\']) {
        return Err(GitHubError::InvalidPath(raw.to_string()));
    }
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(GitHubError::InvalidPath(raw.to_string()));
        }
    }
    Ok(raw)
}

fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

#[derive(Clone)]
struct CachedToken {
    token: String,
    fetched_at: Instant,
}

/// Live GitHub REST API implementation backed by `reqwest` (`rustls`).
pub struct ReqwestGitHubApi {
    client: reqwest::Client,
    base_url: String,
    app_id: String,
    encoding_key: EncodingKey,
    onboarding_tokens: Mutex<HashMap<String, CachedToken>>,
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
            onboarding_tokens: Mutex::new(HashMap::new()),
        })
    }

    fn app_jwt(&self) -> Result<String, GitHubError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| GitHubError::JwtSign(err.to_string()))?
            .as_secs();
        sign_app_jwt(&self.app_id, &self.encoding_key, now)
    }

    fn github_request(
        &self,
        method: reqwest::Method,
        url: &str,
        bearer: &str,
    ) -> reqwest::RequestBuilder {
        self.client
            .request(method, url)
            .bearer_auth(bearer)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    async fn mint_repo_onboarding_token(&self, repo: &str) -> Result<String, GitHubError> {
        {
            let guard = self
                .onboarding_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = guard.get(repo) {
                if cached.fetched_at.elapsed() < ONBOARDING_TOKEN_TTL {
                    return Ok(cached.token.clone());
                }
            }
        }

        let (_, name) = validate_repo_full_name(repo)?;
        let installation_id = self.installation_for_repo(repo).await?;
        let jwt = self.app_jwt()?;
        let url = format!(
            "{}/app/installations/{installation_id}/access_tokens",
            self.base_url
        );
        let permissions = TokenPermissions::onboarding();

        let resp = self
            .github_request(reqwest::Method::POST, &url, &jwt)
            .json(&RepoNameAccessTokenRequest {
                repositories: [name],
                permissions: &permissions,
            })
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

        let token: InstallationToken = resp.json().await?;
        let mut guard = self
            .onboarding_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(
            repo.to_string(),
            CachedToken {
                token: token.token.clone(),
                fetched_at: Instant::now(),
            },
        );
        Ok(token.token)
    }

    async fn get_ref_sha(
        &self,
        owner: &str,
        name: &str,
        branch: &str,
        token: &str,
    ) -> Result<Option<String>, GitHubError> {
        let branch = validate_relative_path(branch)?;
        let url = format!(
            "{}/repos/{owner}/{name}/git/ref/heads/{branch}",
            self.base_url
        );
        let resp = self
            .github_request(reqwest::Method::GET, &url, token)
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }
        let git_ref: GitRefResponse = resp.json().await?;
        Ok(Some(git_ref.object.sha))
    }

    async fn get_file_sha(
        &self,
        owner: &str,
        name: &str,
        branch: &str,
        path: &str,
        token: &str,
    ) -> Result<Option<String>, GitHubError> {
        let encoded_branch = encode_query_component(branch);
        let url = format!(
            "{}/repos/{owner}/{name}/contents/{path}?ref={encoded_branch}",
            self.base_url
        );
        let resp = self
            .github_request(reqwest::Method::GET, &url, token)
            .send()
            .await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }
        let body: ContentShaResponse = resp.json().await?;
        Ok(Some(body.sha))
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

#[derive(Serialize)]
struct RepoNameAccessTokenRequest<'a> {
    repositories: [&'a str; 1],
    permissions: &'a TokenPermissions,
}

#[derive(Serialize)]
struct InstallationAccessTokenRequest<'a> {
    permissions: &'a TokenPermissions,
}

#[derive(Deserialize)]
struct RepoResponse {
    default_branch: String,
}

#[derive(Deserialize)]
struct GitRefResponse {
    object: GitRefObject,
}

#[derive(Deserialize)]
struct GitRefObject {
    sha: String,
}

#[derive(Serialize)]
struct CreateRefRequest<'a> {
    #[serde(rename = "ref")]
    git_ref: String,
    sha: &'a str,
}

#[derive(Serialize)]
struct PutFileRequest<'a> {
    message: &'a str,
    content: &'a str,
    branch: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha: Option<&'a str>,
}

#[derive(Deserialize)]
struct ContentShaResponse {
    sha: String,
}

#[derive(Serialize)]
struct OpenPrRequest<'a> {
    title: &'a str,
    head: &'a str,
    base: &'a str,
    body: &'a str,
}

#[derive(Deserialize)]
struct OpenPrResponse {
    html_url: String,
}

#[derive(Deserialize)]
struct InstallationReposResponse {
    repositories: Vec<InstallationRepoItem>,
}

#[derive(Deserialize)]
struct InstallationRepoItem {
    full_name: String,
}

#[async_trait]
impl GitHubApi for ReqwestGitHubApi {
    async fn installation_for_repo(&self, repo: &str) -> Result<u64, GitHubError> {
        let (owner, name) = validate_repo_full_name(repo)?;
        let jwt = self.app_jwt()?;
        let url = format!("{}/repos/{owner}/{name}/installation", self.base_url);

        let resp = self
            .github_request(reqwest::Method::GET, &url, &jwt)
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
            .github_request(reqwest::Method::POST, &url, &jwt)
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

    async fn default_branch(&self, repo: &str) -> Result<String, GitHubError> {
        let (owner, name) = validate_repo_full_name(repo)?;
        let token = self.mint_repo_onboarding_token(repo).await?;
        let url = format!("{}/repos/{owner}/{name}", self.base_url);

        let resp = self
            .github_request(reqwest::Method::GET, &url, &token)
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
        let body: RepoResponse = resp.json().await?;
        Ok(body.default_branch)
    }

    async fn file_exists(&self, repo: &str, branch: &str, path: &str) -> Result<bool, GitHubError> {
        let (owner, name) = validate_repo_full_name(repo)?;
        let path = validate_relative_path(path)?;
        let token = self.mint_repo_onboarding_token(repo).await?;
        let encoded_branch = encode_query_component(branch);
        let url = format!(
            "{}/repos/{owner}/{name}/contents/{path}?ref={encoded_branch}",
            self.base_url
        );

        let resp = self
            .github_request(reqwest::Method::GET, &url, &token)
            .send()
            .await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }
        Ok(true)
    }

    async fn create_branch(
        &self,
        repo: &str,
        branch: &str,
        from_branch: &str,
    ) -> Result<CreateBranchOutcome, GitHubError> {
        let (owner, name) = validate_repo_full_name(repo)?;
        let branch = validate_relative_path(branch)?;
        let token = self.mint_repo_onboarding_token(repo).await?;

        if self
            .get_ref_sha(owner, name, branch, &token)
            .await?
            .is_some()
        {
            return Ok(CreateBranchOutcome::AlreadyExists);
        }

        let base_sha = self
            .get_ref_sha(owner, name, from_branch, &token)
            .await?
            .ok_or_else(|| GitHubError::Api {
                status: 404,
                message: format!("base branch '{from_branch}' not found in {repo}"),
            })?;

        let url = format!("{}/repos/{owner}/{name}/git/refs", self.base_url);
        let resp = self
            .github_request(reqwest::Method::POST, &url, &token)
            .json(&CreateRefRequest {
                git_ref: format!("refs/heads/{branch}"),
                sha: &base_sha,
            })
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::UNPROCESSABLE_ENTITY {
            let message = resp.text().await.unwrap_or_default();
            if message.contains("Reference already exists") {
                return Ok(CreateBranchOutcome::AlreadyExists);
            }
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }

        Ok(CreateBranchOutcome::Created)
    }

    async fn put_file(
        &self,
        repo: &str,
        branch: &str,
        path: &str,
        content: &str,
        message: &str,
    ) -> Result<(), GitHubError> {
        let (owner, name) = validate_repo_full_name(repo)?;
        let path = validate_relative_path(path)?;
        let token = self.mint_repo_onboarding_token(repo).await?;
        let url = format!("{}/repos/{owner}/{name}/contents/{path}", self.base_url);
        let encoded = BASE64_STANDARD.encode(content.as_bytes());

        let resp = self
            .github_request(reqwest::Method::PUT, &url, &token)
            .json(&PutFileRequest {
                message,
                content: &encoded,
                branch,
                sha: None,
            })
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::UNPROCESSABLE_ENTITY {
            // File may already exist on the base branch; supply its blob sha to update cleanly.
            if let Some(existing_sha) = self.get_file_sha(owner, name, branch, path, &token).await?
            {
                let retry = self
                    .github_request(reqwest::Method::PUT, &url, &token)
                    .json(&PutFileRequest {
                        message,
                        content: &encoded,
                        branch,
                        sha: Some(&existing_sha),
                    })
                    .send()
                    .await?;
                if retry.status().is_success() {
                    return Ok(());
                }
                let retry_status = retry.status().as_u16();
                let retry_msg = retry.text().await.unwrap_or_default();
                return Err(GitHubError::Api {
                    status: retry_status,
                    message: retry_msg,
                });
            }
        }
        if !status.is_success() {
            let err_msg = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message: err_msg,
            });
        }

        Ok(())
    }

    async fn open_pr(
        &self,
        repo: &str,
        title: &str,
        head: &str,
        base: &str,
        body: &str,
    ) -> Result<String, GitHubError> {
        let (owner, name) = validate_repo_full_name(repo)?;
        let token = self.mint_repo_onboarding_token(repo).await?;
        let url = format!("{}/repos/{owner}/{name}/pulls", self.base_url);

        let resp = self
            .github_request(reqwest::Method::POST, &url, &token)
            .json(&OpenPrRequest {
                title,
                head,
                base,
                body,
            })
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api {
                status: status.as_u16(),
                message,
            });
        }
        let pr: OpenPrResponse = resp.json().await?;
        Ok(pr.html_url)
    }

    async fn installation_onboarding_prs(
        &self,
        installation_id: u64,
    ) -> Result<Vec<OnboardingPr>, GitHubError> {
        let jwt = self.app_jwt()?;
        let token_url = format!(
            "{}/app/installations/{installation_id}/access_tokens",
            self.base_url
        );
        let permissions = TokenPermissions::setup_lookup();
        let token_resp = self
            .github_request(reqwest::Method::POST, &token_url, &jwt)
            .json(&InstallationAccessTokenRequest {
                permissions: &permissions,
            })
            .send()
            .await?;

        if token_resp.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !token_resp.status().is_success() {
            let status = token_resp.status().as_u16();
            let message = token_resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api { status, message });
        }
        let inst_token: InstallationToken = token_resp.json().await?;

        let repos_url = format!("{}/installation/repositories?per_page=30", self.base_url);
        let repos_resp = self
            .github_request(reqwest::Method::GET, &repos_url, &inst_token.token)
            .send()
            .await?;
        if !repos_resp.status().is_success() {
            let status = repos_resp.status().as_u16();
            let message = repos_resp.text().await.unwrap_or_default();
            return Err(GitHubError::Api { status, message });
        }
        let repos: InstallationReposResponse = repos_resp.json().await?;

        let mut prs = Vec::new();
        for item in repos.repositories {
            let Ok((owner, name)) = validate_repo_full_name(&item.full_name) else {
                continue;
            };
            let head_filter = encode_query_component(&format!("{owner}:{ONBOARDING_BRANCH_NAME}"));
            let pulls_url = format!(
                "{}/repos/{owner}/{name}/pulls?state=open&head={head_filter}",
                self.base_url
            );
            let pulls_resp = self
                .github_request(reqwest::Method::GET, &pulls_url, &inst_token.token)
                .send()
                .await?;
            if !pulls_resp.status().is_success() {
                continue;
            }
            let open_prs: Vec<OpenPrResponse> = pulls_resp.json().await?;
            for pr in open_prs {
                prs.push(OnboardingPr {
                    repo: item.full_name.clone(),
                    url: pr.html_url,
                });
            }
        }
        Ok(prs)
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
    fn onboarding_permissions_include_workflows_write() {
        let perms = TokenPermissions::onboarding();
        assert_eq!(perms.get("contents"), Some("write"));
        assert_eq!(perms.get("pull_requests"), Some("write"));
        assert_eq!(perms.get("workflows"), Some("write"));
    }

    #[test]
    fn sign_app_jwt_uses_rs256_and_expected_window() {
        let mut rng = rand::rng();
        let priv_key = PrivateKey::new(&mut rng, 2048).expect("generate rsa key");
        let priv_pem = priv_key
            .to_pkcs8_pem(LineEnding::LF)
            .expect("encode priv pem");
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

    #[test]
    fn validate_relative_path_rejects_traversal() {
        assert!(validate_relative_path(".github/workflows/zzzzops.yml").is_ok());
        assert!(validate_relative_path("zzzzops/onboarding").is_ok());
        assert!(validate_relative_path("").is_err());
        assert!(validate_relative_path("/abs/path").is_err());
        assert!(validate_relative_path("../escape").is_err());
        assert!(validate_relative_path("a//b").is_err());
        assert!(validate_relative_path("a?b=1").is_err());
    }
}
