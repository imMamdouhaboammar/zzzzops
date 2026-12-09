//! zzzzops GitHub App gateway HTTP server binary.

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use tokio::net::TcpListener;

use zzzzops_app::config::Config;
use zzzzops_app::github::ReqwestGitHubApi;
use zzzzops_app::oidc::{HttpJwksProvider, OidcVerifier};
use zzzzops_app::webhook::LoggingWebhookDispatcher;
use zzzzops_app::{build_router, AppState};

#[tokio::main]
async fn main() -> ExitCode {
    let config = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("zzzzops-app configuration error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let github = match ReqwestGitHubApi::new(
        config.app_id.clone(),
        &config.app_private_key_pem,
        None,
    ) {
        Ok(api) => Arc::new(api),
        Err(err) => {
            eprintln!("zzzzops-app startup error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let jwks_provider = match HttpJwksProvider::new(None) {
        Ok(provider) => Arc::new(provider),
        Err(err) => {
            eprintln!("zzzzops-app startup error: failed to initialize JWKS client: {err}");
            return ExitCode::FAILURE;
        }
    };

    let oidc = OidcVerifier::new(jwks_provider, config.oidc_audience.clone());
    let state = Arc::new(AppState::new(
        config.webhook_secret.clone(),
        oidc,
        github,
        Arc::new(LoggingWebhookDispatcher),
    ));

    let app = build_router(state);
    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(err) => {
            eprintln!("zzzzops-app failed to bind {addr}: {err}");
            return ExitCode::FAILURE;
        }
    };

    eprintln!("zzzzops-app listening on http://{addr}");
    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!("zzzzops-app server error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    eprintln!("zzzzops-app shutting down");
}
