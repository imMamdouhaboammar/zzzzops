use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rsa::PrivateKey;
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::net::TcpListener;
use tower::ServiceExt;

use zzzzops_app::github::{
    CreateBranchOutcome, GitHubApi, GitHubError, InstallationToken, OnboardingPr, ReqwestGitHubApi,
    TokenPermissions,
};
use zzzzops_app::oidc::{JwksError, JwksProvider, OidcVerifier};
use zzzzops_app::onboarding::{
    onboard, OnboardOutcome, DEFAULT_FILES, ONBOARDING_BRANCH, ONBOARDING_PR_TITLE, WORKFLOW_PATH,
    WORKFLOW_YAML,
};
use zzzzops_app::setup::html_escape;
use zzzzops_app::{build_router, AppState};

type HmacSha256 = Hmac<Sha256>;

const TEST_WEBHOOK_SECRET: &str = "onboarding-test-secret";

struct EmptyJwksProvider;

#[async_trait]
impl JwksProvider for EmptyJwksProvider {
    async fn fetch_jwks(&self) -> Result<jsonwebtoken::jwk::JwkSet, JwksError> {
        Ok(jsonwebtoken::jwk::JwkSet { keys: Vec::new() })
    }
}

#[derive(Debug, Clone)]
struct RecordedPutFile {
    branch: String,
    path: String,
    content: String,
    message: String,
}

#[derive(Debug, Clone)]
struct RecordedPr {
    title: String,
    head: String,
    base: String,
    body: String,
    url: String,
}

#[derive(Default)]
struct FakeOnboardingGitHub {
    default_branch_name: String,
    existing_files: HashSet<(String, String)>,
    existing_branches: Mutex<HashSet<(String, String)>>,
    created_branches: Mutex<Vec<(String, String)>>,
    put_files: Mutex<Vec<RecordedPutFile>>,
    opened_prs: Mutex<Vec<RecordedPr>>,
    installation_prs: HashMap<u64, Vec<OnboardingPr>>,
}

impl FakeOnboardingGitHub {
    fn new(default_branch: &str) -> Arc<Self> {
        Arc::new(Self {
            default_branch_name: default_branch.to_string(),
            existing_files: HashSet::new(),
            existing_branches: Mutex::new(HashSet::new()),
            created_branches: Mutex::new(Vec::new()),
            put_files: Mutex::new(Vec::new()),
            opened_prs: Mutex::new(Vec::new()),
            installation_prs: HashMap::new(),
        })
    }

    fn with_existing_file(mut self, branch: &str, path: &str) -> Self {
        self.existing_files
            .insert((branch.to_string(), path.to_string()));
        self
    }

    fn with_existing_branch(self, repo: &str, branch: &str) -> Self {
        self.existing_branches
            .lock()
            .unwrap()
            .insert((repo.to_string(), branch.to_string()));
        self
    }

    fn with_installation_prs(mut self, installation_id: u64, prs: Vec<OnboardingPr>) -> Self {
        self.installation_prs.insert(installation_id, prs);
        self
    }

    fn recorded_puts(&self) -> Vec<RecordedPutFile> {
        self.put_files.lock().unwrap().clone()
    }

    fn recorded_prs(&self) -> Vec<RecordedPr> {
        self.opened_prs.lock().unwrap().clone()
    }

    fn recorded_branches(&self) -> Vec<(String, String)> {
        self.created_branches.lock().unwrap().clone()
    }
}

#[async_trait]
impl GitHubApi for FakeOnboardingGitHub {
    async fn installation_for_repo(&self, _repo: &str) -> Result<u64, GitHubError> {
        Ok(1)
    }

    async fn mint_token(
        &self,
        installation_id: u64,
        repository_id: u64,
        _permissions: &TokenPermissions,
    ) -> Result<InstallationToken, GitHubError> {
        Ok(InstallationToken {
            token: format!("ghs_test_{installation_id}_{repository_id}"),
            expires_at: "2099-01-01T00:00:00Z".to_string(),
        })
    }

    async fn default_branch(&self, _repo: &str) -> Result<String, GitHubError> {
        Ok(self.default_branch_name.clone())
    }

    async fn file_exists(
        &self,
        _repo: &str,
        branch: &str,
        path: &str,
    ) -> Result<bool, GitHubError> {
        Ok(self
            .existing_files
            .contains(&(branch.to_string(), path.to_string())))
    }

    async fn create_branch(
        &self,
        repo: &str,
        branch: &str,
        from_branch: &str,
    ) -> Result<CreateBranchOutcome, GitHubError> {
        let mut branches = self.existing_branches.lock().unwrap();
        if !branches.insert((repo.to_string(), branch.to_string())) {
            return Ok(CreateBranchOutcome::AlreadyExists);
        }
        self.created_branches
            .lock()
            .unwrap()
            .push((branch.to_string(), from_branch.to_string()));
        Ok(CreateBranchOutcome::Created)
    }

    async fn put_file(
        &self,
        _repo: &str,
        branch: &str,
        path: &str,
        content: &str,
        message: &str,
    ) -> Result<(), GitHubError> {
        self.put_files.lock().unwrap().push(RecordedPutFile {
            branch: branch.to_string(),
            path: path.to_string(),
            content: content.to_string(),
            message: message.to_string(),
        });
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
        let url = format!("https://github.com/{repo}/pull/1");
        self.opened_prs.lock().unwrap().push(RecordedPr {
            title: title.to_string(),
            head: head.to_string(),
            base: base.to_string(),
            body: body.to_string(),
            url: url.clone(),
        });
        Ok(url)
    }

    async fn installation_onboarding_prs(
        &self,
        installation_id: u64,
    ) -> Result<Vec<OnboardingPr>, GitHubError> {
        Ok(self
            .installation_prs
            .get(&installation_id)
            .cloned()
            .unwrap_or_default())
    }
}

fn sign_webhook(secret: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

async fn read_body_string(resp: axum::response::Response) -> String {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf8 body")
}

fn collect_relative_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let entries = std::fs::read_dir(dir).expect("read template dir");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_relative_files(root, &path, out);
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .expect("strip prefix")
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
}

#[tokio::test]
async fn onboarding_opens_pr_with_workflow_and_policy() {
    let github = FakeOnboardingGitHub::new("main");
    let outcome = onboard(&*github, "acme/widget")
        .await
        .expect("onboard should succeed");

    assert_eq!(
        outcome,
        OnboardOutcome::Opened("https://github.com/acme/widget/pull/1".to_string())
    );

    assert_eq!(
        github.recorded_branches(),
        vec![(ONBOARDING_BRANCH.to_string(), "main".to_string())]
    );

    let puts = github.recorded_puts();
    let put_map: BTreeMap<&str, &str> = puts
        .iter()
        .map(|p| (p.path.as_str(), p.content.as_str()))
        .collect();

    assert!(puts.iter().all(|p| p.branch == ONBOARDING_BRANCH));
    assert!(puts.iter().all(|p| !p.message.is_empty()));
    assert_eq!(put_map.get(WORKFLOW_PATH), Some(&WORKFLOW_YAML));
    assert!(put_map.contains_key(".zzzops/POLICY.json"));
    assert!(put_map.contains_key(".zzzops/workflow.json"));
    assert!(put_map.contains_key(".zzzops/prompts/design.md"));
    assert!(put_map.contains_key(".zzzops/prompts/pr_repair.md"));

    // Verify every single file in templates/default/** on disk is embedded and committed.
    let templates_default_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("templates/default");
    let mut disk_files = Vec::new();
    collect_relative_files(
        &templates_default_dir,
        &templates_default_dir,
        &mut disk_files,
    );
    assert!(!disk_files.is_empty());
    for rel in disk_files {
        let target_path = format!(".zzzops/{rel}");
        assert!(
            put_map.contains_key(target_path.as_str()),
            "missing embedded default file {target_path}"
        );
        let disk_content = std::fs::read_to_string(templates_default_dir.join(&rel)).unwrap();
        assert_eq!(put_map[target_path.as_str()], disk_content);
    }
    assert!(DEFAULT_FILES.len() >= 28);

    let prs = github.recorded_prs();
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0].title, ONBOARDING_PR_TITLE);
    assert_eq!(prs[0].head, ONBOARDING_BRANCH);
    assert_eq!(prs[0].base, "main");
    assert_eq!(prs[0].url, "https://github.com/acme/widget/pull/1");
    assert!(prs[0].body.to_lowercase().contains("merge"));
    assert!(prs[0].body.contains("NVIDIA_API_KEY"));
    assert!(prs[0]
        .body
        .contains("https://github.com/acme/widget/settings/secrets/actions/new"));
}

#[tokio::test]
async fn onboarding_skips_when_workflow_present() {
    let github = Arc::new(
        FakeOnboardingGitHub {
            default_branch_name: "main".to_string(),
            ..Default::default()
        }
        .with_existing_file("main", WORKFLOW_PATH),
    );

    let outcome = onboard(&*github, "acme/widget")
        .await
        .expect("onboard should succeed");

    assert_eq!(outcome, OnboardOutcome::AlreadyConfigured);
    assert!(github.recorded_branches().is_empty());
    assert!(github.recorded_puts().is_empty());
    assert!(github.recorded_prs().is_empty());
}

#[tokio::test]
async fn onboarding_skips_when_branch_pending() {
    let github = FakeOnboardingGitHub {
        default_branch_name: "trunk".to_string(),
        ..Default::default()
    }
    .with_existing_branch("acme/widget", ONBOARDING_BRANCH);

    let outcome = onboard(&github, "acme/widget")
        .await
        .expect("onboard should succeed");

    assert_eq!(outcome, OnboardOutcome::AlreadyPending);
    assert!(github.recorded_branches().is_empty());
    assert!(github.recorded_puts().is_empty());
    assert!(github.recorded_prs().is_empty());
}

#[tokio::test]
async fn setup_page_contains_workflow_yaml() {
    let github = Arc::new(
        FakeOnboardingGitHub {
            default_branch_name: "main".to_string(),
            ..Default::default()
        }
        .with_installation_prs(
            42,
            vec![OnboardingPr {
                repo: "acme/widget".to_string(),
                url: "https://github.com/acme/widget/pull/1".to_string(),
            }],
        ),
    );
    let oidc = OidcVerifier::new(Arc::new(EmptyJwksProvider), "zzzzops-app".to_string());
    let state = Arc::new(AppState::with_live_onboarding(
        TEST_WEBHOOK_SECRET.to_string(),
        oidc,
        github,
    ));

    let resp = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/setup?installation_id=42&setup_action=install")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.starts_with("text/html"),
        "expected text/html, got {content_type}"
    );

    let html = read_body_string(resp).await;
    assert!(html.contains("<pre>"), "expected <pre> tag in setup HTML");
    assert!(
        html.contains(&html_escape(WORKFLOW_YAML)),
        "expected HTML-escaped workflow YAML inside <pre>"
    );
    assert!(html.contains("NVIDIA_API_KEY"));
    assert!(html.contains("https://github.com/acme/widget/pull/1"));
    assert!(html.contains("https://github.com/acme/widget/settings/secrets/actions/new"));
    assert!(
        !html.contains("<form"),
        "setup page must not render any form"
    );
    assert!(
        !html.contains("<input"),
        "setup page must not collect secrets"
    );
}

#[tokio::test]
async fn webhook_installation_events_trigger_onboarding_and_populate_setup_page() {
    let github = FakeOnboardingGitHub::new("main");
    let oidc = OidcVerifier::new(Arc::new(EmptyJwksProvider), "zzzzops-app".to_string());
    let state = Arc::new(AppState::with_live_onboarding(
        TEST_WEBHOOK_SECRET.to_string(),
        oidc,
        github.clone(),
    ));

    let payload = br#"{"action":"created","installation":{"id":77},"repositories":[{"full_name":"acme/alpha"}]}"#;
    let sig = sign_webhook(TEST_WEBHOOK_SECRET, payload);
    let resp = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header("X-Hub-Signature-256", &sig)
                .header("X-GitHub-Event", "installation")
                .header("X-GitHub-Delivery", "deliv-onboard-1")
                .body(Body::from(payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    assert_eq!(github.recorded_prs().len(), 1);

    let added_payload = br#"{"action":"added","installation":{"id":77},"repositories_added":[{"full_name":"acme/beta"}]}"#;
    let added_sig = sign_webhook(TEST_WEBHOOK_SECRET, added_payload);
    let added_resp = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header("X-Hub-Signature-256", &added_sig)
                .header("X-GitHub-Event", "installation_repositories")
                .header("X-GitHub-Delivery", "deliv-onboard-2")
                .body(Body::from(added_payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(added_resp.status(), StatusCode::ACCEPTED);
    assert_eq!(github.recorded_prs().len(), 2);

    let setup_resp = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/setup?installation_id=77")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(setup_resp.status(), StatusCode::OK);
    let html = read_body_string(setup_resp).await;
    assert!(html.contains("https://github.com/acme/alpha/pull/1"));
    assert!(html.contains("https://github.com/acme/beta/pull/1"));
}

#[tokio::test]
async fn setup_rejects_invalid_installation_id_with_problem_details() {
    let github = FakeOnboardingGitHub::new("main");
    let oidc = OidcVerifier::new(Arc::new(EmptyJwksProvider), "zzzzops-app".to_string());
    let state = Arc::new(AppState::with_live_onboarding(
        TEST_WEBHOOK_SECRET.to_string(),
        oidc,
        github,
    ));

    let resp = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/setup?installation_id=not-a-number")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    let body: Value = serde_json::from_str(&read_body_string(resp).await).unwrap();
    assert_eq!(body["status"], 400);
}

#[tokio::test]
async fn setup_escapes_html_and_rejects_non_http_pr_links() {
    let github = Arc::new(
        FakeOnboardingGitHub {
            default_branch_name: "main".to_string(),
            ..Default::default()
        }
        .with_installation_prs(
            88,
            vec![
                OnboardingPr {
                    repo: "acme/<script>alert(1)</script>".to_string(),
                    url: "javascript:alert(1)".to_string(),
                },
                OnboardingPr {
                    repo: "acme/good".to_string(),
                    url: "https://github.com/acme/good/pull/2?x=1&y=2".to_string(),
                },
            ],
        ),
    );
    let oidc = OidcVerifier::new(Arc::new(EmptyJwksProvider), "zzzzops-app".to_string());
    let state = Arc::new(AppState::with_live_onboarding(
        TEST_WEBHOOK_SECRET.to_string(),
        oidc,
        github,
    ));

    let resp = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/setup?installation_id=88")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = read_body_string(resp).await;
    assert!(!html.contains("<script>"));
    assert!(!html.contains("javascript:alert"));
    assert!(html.contains("&lt;script&gt;"));
    assert!(html.contains("https://github.com/acme/good/pull/2?x=1&amp;y=2"));
}

#[tokio::test]
async fn reqwest_github_api_onboarding_mints_workflows_write_token_and_creates_pr() {
    #[derive(Default)]
    struct MockServerState {
        token_requests: Mutex<Vec<Value>>,
        put_requests: Mutex<Vec<(String, Value)>>,
        pr_requests: Mutex<Vec<Value>>,
    }

    let mock_state = Arc::new(MockServerState::default());

    let app = Router::new()
        .route(
            "/repos/acme/demo/installation",
            get(|| async { Json(json!({ "id": 505 })) }),
        )
        .route(
            "/app/installations/505/access_tokens",
            post({
                let mock_state = mock_state.clone();
                move |Json(body): Json<Value>| async move {
                    mock_state.token_requests.lock().unwrap().push(body);
                    Json(json!({
                        "token": "ghs_onboarding_secret",
                        "expires_at": "2099-01-01T00:00:00Z"
                    }))
                }
            }),
        )
        .route(
            "/repos/acme/demo",
            get(|| async { Json(json!({ "default_branch": "main" })) }),
        )
        .route(
            "/repos/acme/demo/contents/{*path}",
            get(|| async { (StatusCode::NOT_FOUND, Json(json!({"message": "Not Found"}))) }).put({
                let mock_state = mock_state.clone();
                move |axum::extract::Path(path): axum::extract::Path<String>,
                      Json(body): Json<Value>| async move {
                    mock_state.put_requests.lock().unwrap().push((path, body));
                    (StatusCode::CREATED, Json(json!({ "content": {} })))
                }
            }),
        )
        .route(
            "/repos/acme/demo/git/ref/heads/{*branch}",
            get(
                |axum::extract::Path(branch): axum::extract::Path<String>| async move {
                    if branch == "main" {
                        (
                            StatusCode::OK,
                            Json(
                                json!({ "ref": "refs/heads/main", "object": { "sha": "abc123" } }),
                            ),
                        )
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({"message": "Not Found"})))
                    }
                },
            ),
        )
        .route(
            "/repos/acme/demo/git/refs",
            post(|| async {
                (
                    StatusCode::CREATED,
                    Json(json!({ "ref": "refs/heads/zzzzops/onboarding" })),
                )
            }),
        )
        .route(
            "/repos/acme/demo/pulls",
            post({
                let mock_state = mock_state.clone();
                move |Json(body): Json<Value>| async move {
                    mock_state.pr_requests.lock().unwrap().push(body);
                    (
                        StatusCode::CREATED,
                        Json(json!({ "html_url": "https://github.com/acme/demo/pull/9" })),
                    )
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mut rng = rand::rng();
    let key = PrivateKey::new(&mut rng, 2048).unwrap();
    let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();

    let api =
        ReqwestGitHubApi::new("12345".to_string(), &pem, Some(format!("http://{addr}"))).unwrap();

    let outcome = onboard(&api, "acme/demo").await.unwrap();
    assert_eq!(
        outcome,
        OnboardOutcome::Opened("https://github.com/acme/demo/pull/9".to_string())
    );

    let token_reqs = mock_state.token_requests.lock().unwrap();
    assert_eq!(
        token_reqs.len(),
        1,
        "onboarding should mint and reuse one onboarding token per repo"
    );
    assert_eq!(token_reqs[0]["repositories"], json!(["demo"]));
    assert_eq!(token_reqs[0]["permissions"]["workflows"], "write");
    assert_eq!(token_reqs[0]["permissions"]["contents"], "write");
    assert_eq!(token_reqs[0]["permissions"]["pull_requests"], "write");

    let puts = mock_state.put_requests.lock().unwrap();
    assert!(puts.iter().any(|(p, _)| p == WORKFLOW_PATH));
    let prs = mock_state.pr_requests.lock().unwrap();
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0]["title"], ONBOARDING_PR_TITLE);
    assert_eq!(prs[0]["head"], ONBOARDING_BRANCH);
    assert_eq!(prs[0]["base"], "main");
}

#[tokio::test]
async fn setup_without_installation_id_renders_static_instructions() {
    let github = FakeOnboardingGitHub::new("main");
    let oidc = OidcVerifier::new(Arc::new(EmptyJwksProvider), "zzzzops-app".to_string());
    let state = Arc::new(AppState::with_live_onboarding(
        TEST_WEBHOOK_SECRET.to_string(),
        oidc,
        github,
    ));

    let resp = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/setup")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let html = read_body_string(resp).await;
    assert!(html.contains("<pre>"));
    assert!(html.contains(&html_escape(WORKFLOW_YAML)));
    assert!(html.contains("NVIDIA_API_KEY"));
    assert!(!html.contains("<form"));
}

#[tokio::test]
async fn reqwest_github_api_put_file_retries_with_sha_and_setup_discovers_open_pr() {
    #[derive(Default)]
    struct RetryState {
        put_attempts: Mutex<Vec<Value>>,
    }

    let retry_state = Arc::new(RetryState::default());

    let app = Router::new()
        .route(
            "/repos/acme/existing/installation",
            get(|| async { Json(json!({ "id": 909 })) }),
        )
        .route(
            "/app/installations/909/access_tokens",
            post(|| async {
                Json(json!({
                    "token": "ghs_lookup_token",
                    "expires_at": "2099-01-01T00:00:00Z"
                }))
            }),
        )
        .route(
            "/repos/acme/existing/contents/{*path}",
            get(|| async { Json(json!({ "sha": "existing-blob-sha" })) }).put({
                let retry_state = retry_state.clone();
                move |Json(body): Json<Value>| async move {
                    let mut attempts = retry_state.put_attempts.lock().unwrap();
                    attempts.push(body.clone());
                    if body.get("sha").is_none() {
                        (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"message": "Invalid request. \"sha\" wasn't supplied."})),
                        )
                    } else {
                        (StatusCode::OK, Json(json!({ "content": {} })))
                    }
                }
            }),
        )
        .route(
            "/repos/acme/existing/git/ref/heads/{*branch}",
            get(|| async {
                (
                    StatusCode::OK,
                    Json(json!({ "ref": "refs/heads/zzzzops/onboarding", "object": { "sha": "def" } })),
                )
            }),
        )
        .route(
            "/installation/repositories",
            get(|| async { Json(json!({ "repositories": [{ "full_name": "acme/existing" }] })) }),
        )
        .route(
            "/repos/acme/existing/pulls",
            get(|| async {
                Json(json!([{ "html_url": "https://github.com/acme/existing/pull/12" }]))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mut rng = rand::rng();
    let key = PrivateKey::new(&mut rng, 2048).unwrap();
    let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();

    let api = Arc::new(
        ReqwestGitHubApi::new("12345".to_string(), &pem, Some(format!("http://{addr}"))).unwrap(),
    );

    assert_eq!(
        api.create_branch("acme/existing", ONBOARDING_BRANCH, "main")
            .await
            .unwrap(),
        CreateBranchOutcome::AlreadyExists
    );

    api.put_file(
        "acme/existing",
        ONBOARDING_BRANCH,
        ".zzzops/POLICY.json",
        "{}",
        "update policy",
    )
    .await
    .unwrap();

    {
        let attempts = retry_state.put_attempts.lock().unwrap();
        assert_eq!(attempts.len(), 2);
        assert!(attempts[0].get("sha").is_none());
        assert_eq!(attempts[1]["sha"], "existing-blob-sha");
    }

    let oidc = OidcVerifier::new(Arc::new(EmptyJwksProvider), "zzzzops-app".to_string());
    let state = Arc::new(AppState::with_live_onboarding(
        TEST_WEBHOOK_SECRET.to_string(),
        oidc,
        api,
    ));

    let resp = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/setup?installation_id=909")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = read_body_string(resp).await;
    assert!(html.contains("https://github.com/acme/existing/pull/12"));
}
