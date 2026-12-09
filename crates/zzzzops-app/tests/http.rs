use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use jsonwebtoken::jwk::{
    AlgorithmParameters, CommonParameters, Jwk, JwkSet, KeyAlgorithm, PublicKeyUse,
    RSAKeyParameters, RSAKeyType,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::PrivateKey;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::Sha256;
use tower::ServiceExt;

use zzzzops_app::github::{
    CreateBranchOutcome, GitHubApi, GitHubError, InstallationToken, TokenPermissions,
};
use zzzzops_app::oidc::{JwksError, JwksProvider, OidcVerifier, GITHUB_OIDC_ISSUER};
use zzzzops_app::webhook::{WebhookDispatcher, WebhookEvent};
use zzzzops_app::{build_router, AppState};

type HmacSha256 = Hmac<Sha256>;

const TEST_WEBHOOK_SECRET: &str = "test-webhook-secret-value";
const TEST_AUDIENCE: &str = "zzzzops-app";

struct RsaKeypair {
    kid: String,
    encoding_key: EncodingKey,
    jwk: Jwk,
}

impl RsaKeypair {
    fn generate(kid: &str) -> Self {
        let mut rng = rand::rng();
        let private_key = PrivateKey::new(&mut rng, 2048).expect("generate 2048-bit RSA key");
        let public_key = private_key.to_public_key();
        let pem = private_key
            .to_pkcs8_pem(LineEnding::LF)
            .expect("encode pkcs8 pem");
        let encoding_key =
            EncodingKey::from_rsa_pem(pem.as_bytes()).expect("create jwt encoding key");

        let n_raw = public_key.n().as_ref().to_be_bytes();
        let e_raw = public_key.e().to_be_bytes();
        let n_bytes = trim_leading_zeros(&n_raw);
        let e_bytes = trim_leading_zeros(&e_raw);

        let jwk = Jwk {
            common: CommonParameters {
                public_key_use: Some(PublicKeyUse::Signature),
                key_operations: None,
                key_algorithm: Some(KeyAlgorithm::RS256),
                key_id: Some(kid.to_string()),
                x509_url: None,
                x509_chain: None,
                x509_sha1_fingerprint: None,
                x509_sha256_fingerprint: None,
            },
            algorithm: AlgorithmParameters::RSA(RSAKeyParameters {
                key_type: RSAKeyType::RSA,
                n: URL_SAFE_NO_PAD.encode(n_bytes),
                e: URL_SAFE_NO_PAD.encode(e_bytes),
            }),
        };

        Self {
            kid: kid.to_string(),
            encoding_key,
            jwk,
        }
    }

    fn sign_oidc(&self, claims: &TestOidcClaims) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.kid.clone());
        jsonwebtoken::encode(&header, claims, &self.encoding_key).expect("sign test OIDC JWT")
    }
}

fn trim_leading_zeros(bytes: &[u8]) -> &[u8] {
    let first_non_zero = bytes
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(bytes.len() - 1);
    &bytes[first_non_zero..]
}

#[derive(Debug, Serialize)]
struct TestOidcClaims {
    iss: String,
    aud: String,
    exp: u64,
    iat: u64,
    repository: String,
    repository_id: String,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_secs()
}

struct StubJwksProvider {
    sets: Mutex<Vec<JwkSet>>,
    fetch_count: Mutex<usize>,
}

impl StubJwksProvider {
    fn single(jwk: Jwk) -> Arc<Self> {
        Arc::new(Self {
            sets: Mutex::new(vec![JwkSet { keys: vec![jwk] }]),
            fetch_count: Mutex::new(0),
        })
    }

    fn sequence(sets: Vec<JwkSet>) -> Arc<Self> {
        Arc::new(Self {
            sets: Mutex::new(sets),
            fetch_count: Mutex::new(0),
        })
    }

    fn fetches(&self) -> usize {
        *self.fetch_count.lock().unwrap()
    }
}

#[async_trait]
impl JwksProvider for StubJwksProvider {
    async fn fetch_jwks(&self) -> Result<JwkSet, JwksError> {
        let mut count = self.fetch_count.lock().unwrap();
        let idx = *count;
        *count += 1;
        let sets = self.sets.lock().unwrap();
        let chosen = sets
            .get(idx)
            .or_else(|| sets.last())
            .cloned()
            .expect("at least one JWKS");
        Ok(chosen)
    }
}

#[derive(Debug, Clone)]
struct RecordedMint {
    installation_id: u64,
    repository_id: u64,
    permissions: TokenPermissions,
}

#[derive(Default)]
struct FakeGitHubApi {
    installations: HashMap<String, u64>,
    mints: Mutex<Vec<RecordedMint>>,
}

impl FakeGitHubApi {
    fn with_repo(repo: &str, installation_id: u64) -> Arc<Self> {
        let mut installations = HashMap::new();
        installations.insert(repo.to_string(), installation_id);
        Arc::new(Self {
            installations,
            mints: Mutex::new(Vec::new()),
        })
    }

    fn empty() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn recorded_mints(&self) -> Vec<RecordedMint> {
        self.mints.lock().unwrap().clone()
    }
}

#[async_trait]
impl GitHubApi for FakeGitHubApi {
    async fn installation_for_repo(&self, repo: &str) -> Result<u64, GitHubError> {
        self.installations
            .get(repo)
            .copied()
            .ok_or_else(|| GitHubError::NotInstalled(repo.to_string()))
    }

    async fn mint_token(
        &self,
        installation_id: u64,
        repository_id: u64,
        permissions: &TokenPermissions,
    ) -> Result<InstallationToken, GitHubError> {
        self.mints.lock().unwrap().push(RecordedMint {
            installation_id,
            repository_id,
            permissions: permissions.clone(),
        });
        Ok(InstallationToken {
            token: format!("ghs_test_token_{installation_id}_{repository_id}"),
            expires_at: "2099-01-01T00:00:00Z".to_string(),
        })
    }

    async fn default_branch(&self, _repo: &str) -> Result<String, GitHubError> {
        Ok("main".to_string())
    }

    async fn file_exists(
        &self,
        _repo: &str,
        _branch: &str,
        _path: &str,
    ) -> Result<bool, GitHubError> {
        Ok(false)
    }

    async fn create_branch(
        &self,
        _repo: &str,
        _branch: &str,
        _from_branch: &str,
    ) -> Result<CreateBranchOutcome, GitHubError> {
        Ok(CreateBranchOutcome::Created)
    }

    async fn put_file(
        &self,
        _repo: &str,
        _branch: &str,
        _path: &str,
        _content: &str,
        _message: &str,
    ) -> Result<(), GitHubError> {
        Ok(())
    }

    async fn open_pr(
        &self,
        repo: &str,
        _title: &str,
        _head: &str,
        _base: &str,
        _body: &str,
    ) -> Result<String, GitHubError> {
        Ok(format!("https://github.com/{repo}/pull/1"))
    }
}

#[derive(Default)]
struct RecordingDispatcher {
    events: Mutex<Vec<WebhookEvent>>,
}

impl RecordingDispatcher {
    fn recorded(&self) -> Vec<WebhookEvent> {
        self.events.lock().unwrap().clone()
    }
}

#[async_trait]
impl WebhookDispatcher for RecordingDispatcher {
    async fn dispatch(&self, event: WebhookEvent) {
        self.events.lock().unwrap().push(event);
    }
}

fn sign_webhook(secret: &str, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(digest))
}

fn make_state(
    jwks: Arc<dyn JwksProvider>,
    github: Arc<dyn GitHubApi>,
    dispatcher: Arc<dyn WebhookDispatcher>,
) -> Arc<AppState> {
    let oidc = OidcVerifier::new(jwks, TEST_AUDIENCE.to_string());
    Arc::new(AppState::new(
        TEST_WEBHOOK_SECRET.to_string(),
        oidc,
        github,
        dispatcher,
    ))
}

async fn read_json_body(resp: axum::response::Response) -> Value {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect response body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("parse response JSON")
}

#[tokio::test]
async fn health_returns_ok_true() {
    let keypair = RsaKeypair::generate("k1");
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk),
        FakeGitHubApi::empty(),
        Arc::new(RecordingDispatcher::default()),
    ));

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json_body(resp).await;
    assert_eq!(body, json!({"ok": true}));
}

#[tokio::test]
async fn webhook_rejects_bad_signature_401() {
    let keypair = RsaKeypair::generate("k1");
    let dispatcher = Arc::new(RecordingDispatcher::default());
    let state = make_state(
        StubJwksProvider::single(keypair.jwk),
        FakeGitHubApi::empty(),
        dispatcher.clone(),
    );

    let payload = br#"{"action":"created"}"#;

    // 1) Wrong signature
    let resp = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header(
                    "X-Hub-Signature-256",
                    "sha256=0000000000000000000000000000000000000000000000000000000000000000",
                )
                .header("X-GitHub-Event", "installation")
                .header("X-GitHub-Delivery", "deliv-bad-sig")
                .body(Body::from(payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    let body = read_json_body(resp).await;
    assert_eq!(body["status"], 401);
    assert!(dispatcher.recorded().is_empty());

    // 2) Missing signature
    let resp_missing = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header("X-GitHub-Event", "installation")
                .header("X-GitHub-Delivery", "deliv-no-sig")
                .body(Body::from(payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp_missing.status(), StatusCode::UNAUTHORIZED);
    assert!(dispatcher.recorded().is_empty());
}

#[tokio::test]
async fn webhook_duplicate_delivery_is_noop() {
    let keypair = RsaKeypair::generate("k1");
    let dispatcher = Arc::new(RecordingDispatcher::default());
    let state = make_state(
        StubJwksProvider::single(keypair.jwk),
        FakeGitHubApi::empty(),
        dispatcher.clone(),
    );

    let payload = br#"{"action":"created","installation":{"id":99},"repositories":[{"full_name":"acme/widget"}]}"#;
    let sig = sign_webhook(TEST_WEBHOOK_SECRET, payload);

    let first = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header("X-Hub-Signature-256", &sig)
                .header("X-GitHub-Event", "installation")
                .header("X-GitHub-Delivery", "deliv-dup-1")
                .body(Body::from(payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert!(first.status().is_success());
    assert_eq!(dispatcher.recorded().len(), 1);

    let second = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header("X-Hub-Signature-256", &sig)
                .header("X-GitHub-Event", "installation")
                .header("X-GitHub-Delivery", "deliv-dup-1")
                .body(Body::from(payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(second.status(), StatusCode::OK);
    let body = read_json_body(second).await;
    assert_eq!(body, json!({"duplicate": true}));
    assert_eq!(
        dispatcher.recorded().len(),
        1,
        "duplicate delivery must not re-dispatch"
    );
}

#[tokio::test]
async fn webhook_dispatches_installation_events_and_ignores_others() {
    let keypair = RsaKeypair::generate("k1");
    let dispatcher = Arc::new(RecordingDispatcher::default());
    let state = make_state(
        StubJwksProvider::single(keypair.jwk),
        FakeGitHubApi::empty(),
        dispatcher.clone(),
    );

    // installation_repositories.added -> dispatched
    let added_payload = br#"{"action":"added","installation":{"id":42},"repositories_added":[{"full_name":"acme/repo-b"}]}"#;
    let added_sig = sign_webhook(TEST_WEBHOOK_SECRET, added_payload);
    let resp_added = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header("X-Hub-Signature-256", &added_sig)
                .header("X-GitHub-Event", "installation_repositories")
                .header("X-GitHub-Delivery", "deliv-added-1")
                .body(Body::from(added_payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(resp_added.status().is_success());
    assert_eq!(
        dispatcher.recorded(),
        vec![WebhookEvent::InstallationRepositoriesAdded {
            installation_id: 42,
            repositories: vec!["acme/repo-b".to_string()],
        }]
    );

    // push event -> 204 No Content, not dispatched
    let push_payload = br#"{"ref":"refs/heads/main"}"#;
    let push_sig = sign_webhook(TEST_WEBHOOK_SECRET, push_payload);
    let resp_push = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/webhook")
                .header("X-Hub-Signature-256", &push_sig)
                .header("X-GitHub-Event", "push")
                .header("X-GitHub-Delivery", "deliv-push-1")
                .body(Body::from(push_payload.as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_push.status(), StatusCode::NO_CONTENT);
    assert_eq!(dispatcher.recorded().len(), 1);
}

#[tokio::test]
async fn token_rejects_wrong_audience() {
    let keypair = RsaKeypair::generate("k1");
    let github = FakeGitHubApi::with_repo("acme/demo", 777);
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk.clone()),
        github.clone(),
        Arc::new(RecordingDispatcher::default()),
    ));

    let now = now_secs();
    let jwt = keypair.sign_oidc(&TestOidcClaims {
        iss: GITHUB_OIDC_ISSUER.to_string(),
        aud: "wrong-audience".to_string(),
        exp: now + 300,
        iat: now,
        repository: "acme/demo".to_string(),
        repository_id: "123456".to_string(),
    });

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(github.recorded_mints().is_empty());
}

#[tokio::test]
async fn token_rejects_expired() {
    let keypair = RsaKeypair::generate("k1");
    let github = FakeGitHubApi::with_repo("acme/demo", 777);
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk.clone()),
        github.clone(),
        Arc::new(RecordingDispatcher::default()),
    ));

    let now = now_secs();
    let jwt = keypair.sign_oidc(&TestOidcClaims {
        iss: GITHUB_OIDC_ISSUER.to_string(),
        aud: TEST_AUDIENCE.to_string(),
        exp: now - 120,
        iat: now - 420,
        repository: "acme/demo".to_string(),
        repository_id: "123456".to_string(),
    });

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(github.recorded_mints().is_empty());
}

#[tokio::test]
async fn token_mints_scoped_to_repository_id() {
    let keypair = RsaKeypair::generate("k1");
    let github = FakeGitHubApi::with_repo("acme/demo", 777);
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk.clone()),
        github.clone(),
        Arc::new(RecordingDispatcher::default()),
    ));

    let now = now_secs();
    let jwt = keypair.sign_oidc(&TestOidcClaims {
        iss: GITHUB_OIDC_ISSUER.to_string(),
        aud: TEST_AUDIENCE.to_string(),
        exp: now + 300,
        iat: now,
        repository: "acme/demo".to_string(),
        repository_id: "987654321".to_string(),
    });

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body = read_json_body(resp).await;
    assert_eq!(body["token"], "ghs_test_token_777_987654321");
    assert_eq!(body["expires_at"], "2099-01-01T00:00:00Z");

    let mints = github.recorded_mints();
    assert_eq!(mints.len(), 1);
    assert_eq!(mints[0].installation_id, 777);
    assert_eq!(mints[0].repository_id, 987654321);

    let perms_json = serde_json::to_value(&mints[0].permissions).unwrap();
    assert_eq!(perms_json["contents"], "write");
    assert_eq!(perms_json["pull_requests"], "write");
    assert_eq!(perms_json["issues"], "write");
    assert_eq!(perms_json["checks"], "read");
    assert!(
        perms_json.get("workflows").is_none(),
        "runner token permissions must never include workflows"
    );
}

#[tokio::test]
async fn token_403_when_not_installed() {
    let keypair = RsaKeypair::generate("k1");
    let github = FakeGitHubApi::empty();
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk.clone()),
        github,
        Arc::new(RecordingDispatcher::default()),
    ));

    let now = now_secs();
    let jwt = keypair.sign_oidc(&TestOidcClaims {
        iss: GITHUB_OIDC_ISSUER.to_string(),
        aud: TEST_AUDIENCE.to_string(),
        exp: now + 300,
        iat: now,
        repository: "acme/uninstalled".to_string(),
        repository_id: "42".to_string(),
    });

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    let body = read_json_body(resp).await;
    assert_eq!(body["status"], 403);
    let problem_type = body["type"].as_str().expect("problem type string");
    assert!(
        problem_type.ends_with("/not-installed"),
        "expected .../not-installed problem type, got {problem_type}"
    );
}

#[tokio::test]
async fn token_refetches_jwks_once_on_unknown_kid() {
    let keypair_1 = RsaKeypair::generate("kid-1");
    let keypair_2 = RsaKeypair::generate("kid-2");
    let jwks = StubJwksProvider::sequence(vec![
        JwkSet {
            keys: vec![keypair_1.jwk.clone()],
        },
        JwkSet {
            keys: vec![keypair_1.jwk.clone(), keypair_2.jwk.clone()],
        },
    ]);
    let github = FakeGitHubApi::with_repo("acme/demo", 101);
    let state = make_state(
        jwks.clone(),
        github,
        Arc::new(RecordingDispatcher::default()),
    );

    let now = now_secs();
    // First call primes cache with kid-1
    let jwt1 = keypair_1.sign_oidc(&TestOidcClaims {
        iss: GITHUB_OIDC_ISSUER.to_string(),
        aud: TEST_AUDIENCE.to_string(),
        exp: now + 300,
        iat: now,
        repository: "acme/demo".to_string(),
        repository_id: "55".to_string(),
    });
    let resp1 = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt1}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    assert_eq!(jwks.fetches(), 1);

    // Second call uses kid-2 -> unknown in cache -> triggers single refetch -> succeeds
    let jwt2 = keypair_2.sign_oidc(&TestOidcClaims {
        iss: GITHUB_OIDC_ISSUER.to_string(),
        aud: TEST_AUDIENCE.to_string(),
        exp: now + 300,
        iat: now,
        repository: "acme/demo".to_string(),
        repository_id: "55".to_string(),
    });
    let resp2 = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(jwks.fetches(), 2);
}

#[tokio::test]
async fn problem_details_shape() {
    let keypair = RsaKeypair::generate("k1");
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk),
        FakeGitHubApi::empty(),
        Arc::new(RecordingDispatcher::default()),
    ));

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );
    let body = read_json_body(resp).await;
    let obj = body.as_object().expect("problem details JSON object");
    assert!(
        obj.get("type").and_then(Value::as_str).is_some(),
        "missing string type"
    );
    assert!(
        obj.get("title").and_then(Value::as_str).is_some(),
        "missing string title"
    );
    assert_eq!(
        obj.get("status").and_then(Value::as_u64),
        Some(401),
        "missing matching status"
    );
    assert!(
        obj.get("detail").and_then(Value::as_str).is_some(),
        "missing string detail"
    );
}

#[tokio::test]
async fn token_rejects_wrong_issuer() {
    let keypair = RsaKeypair::generate("k1");
    let github = FakeGitHubApi::with_repo("acme/demo", 777);
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk.clone()),
        github.clone(),
        Arc::new(RecordingDispatcher::default()),
    ));

    let now = now_secs();
    let jwt = keypair.sign_oidc(&TestOidcClaims {
        iss: "https://evil.example.com".to_string(),
        aud: TEST_AUDIENCE.to_string(),
        exp: now + 300,
        iat: now,
        repository: "acme/demo".to_string(),
        repository_id: "123456".to_string(),
    });

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(github.recorded_mints().is_empty());
}

#[tokio::test]
async fn token_rejects_missing_audience() {
    #[derive(Serialize)]
    struct ClaimsWithoutAudience {
        iss: String,
        exp: u64,
        iat: u64,
        repository: String,
        repository_id: String,
    }

    let keypair = RsaKeypair::generate("k1");
    let github = FakeGitHubApi::with_repo("acme/demo", 777);
    let app = build_router(make_state(
        StubJwksProvider::single(keypair.jwk.clone()),
        github.clone(),
        Arc::new(RecordingDispatcher::default()),
    ));

    let now = now_secs();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(keypair.kid.clone());
    let jwt = jsonwebtoken::encode(
        &header,
        &ClaimsWithoutAudience {
            iss: GITHUB_OIDC_ISSUER.to_string(),
            exp: now + 300,
            iat: now,
            repository: "acme/demo".to_string(),
            repository_id: "123456".to_string(),
        },
        &keypair.encoding_key,
    )
    .expect("sign test OIDC JWT without aud");

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(header::AUTHORIZATION, format!("Bearer {jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(github.recorded_mints().is_empty());
}

#[tokio::test]
async fn token_debounces_unknown_kid_jwks_refetch() {
    let keypair_1 = RsaKeypair::generate("kid-1");
    let keypair_2 = RsaKeypair::generate("kid-2");
    let keypair_3 = RsaKeypair::generate("kid-3");
    let jwks = StubJwksProvider::sequence(vec![
        JwkSet {
            keys: vec![keypair_1.jwk.clone()],
        },
        JwkSet {
            keys: vec![keypair_1.jwk.clone()],
        },
    ]);
    let github = FakeGitHubApi::with_repo("acme/demo", 101);
    let state = make_state(
        jwks.clone(),
        github.clone(),
        Arc::new(RecordingDispatcher::default()),
    );

    let now = now_secs();
    let claims = TestOidcClaims {
        iss: GITHUB_OIDC_ISSUER.to_string(),
        aud: TEST_AUDIENCE.to_string(),
        exp: now + 300,
        iat: now,
        repository: "acme/demo".to_string(),
        repository_id: "55".to_string(),
    };

    // 1. Prime cache with kid-1
    let resp1 = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", keypair_1.sign_oidc(&claims)),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    assert_eq!(jwks.fetches(), 1);

    // 2. Unknown kid-2 triggers one refresh (fetches == 2)
    let resp2 = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", keypair_2.sign_oidc(&claims)),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(jwks.fetches(), 2);

    // 3. Another unknown kid-3 within 30s cooldown must NOT trigger an outbound JWKS fetch
    let resp3 = build_router(state)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/token")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", keypair_3.sign_oidc(&claims)),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(jwks.fetches(), 2);
}

#[test]
fn binary_exits_nonzero_with_missing_env_var_on_stderr() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_zzzzops-app"))
        .env_clear()
        .output()
        .expect("spawn zzzzops-app binary");

    assert!(!output.status.success(), "missing env must exit non-zero");
    assert!(
        output.stdout.is_empty(),
        "human diagnostics must never go to stdout"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ZZZZOPS_APP_ID"),
        "expected missing variable name ZZZZOPS_APP_ID on stderr, got: {stderr}"
    );
}
