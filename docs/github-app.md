# zzzzops GitHub App Operator Runbook

`crates/zzzzops-app` is the HTTP gateway for the `zzzzops` GitHub App. It handles installation webhook events (`POST /webhook`), exchanges GitHub Actions OIDC JWTs for scoped installation tokens (`POST /token`), and exposes a liveness probe (`GET /health`).

## 1. GitHub App Manifest & Registration

Register a public GitHub App with the following configuration:

| Setting | Value |
| :--- | :--- |
| **Webhook URL** | `https://<host>/webhook` |
| **Setup URL** | `https://<host>/setup` |
| **Visibility** | Public |

### Repository Permissions

| Permission | Access |
| :--- | :--- |
| **Contents** | Read and write |
| **Pull requests** | Read and write |
| **Issues** | Read and write |
| **Checks** | Read-only |
| **Workflows** | Read and write |
| **Metadata** | Read-only |

### Subscribe to Events

- `Installation`
- `Installation repositories`

## 2. Runtime Configuration & Secrets

`zzzzops-app` reads its configuration from environment variables (`crates/zzzzops-app/src/config.rs`):

| Variable | Required | Default | Description |
| :--- | :--- | :--- | :--- |
| `ZZZZOPS_APP_ID` | Yes | — | Numeric GitHub App ID |
| `ZZZZOPS_APP_PRIVATE_KEY` | Yes | — | PEM-encoded GitHub App private key (supports `\n`-escaped single-line values) |
| `ZZZZOPS_WEBHOOK_SECRET` | Yes | — | Webhook HMAC-SHA256 secret |
| `ZZZZOPS_OIDC_AUDIENCE` | No | `zzzzops-app` | Expected `aud` claim on GitHub Actions OIDC JWTs |
| `PORT` | No | `8080` | TCP port the HTTP server binds to (`0.0.0.0:$PORT`) |

Never commit private keys or webhook secrets to the repository or print them in logs. Store them only as Fly.io secrets:

```sh
fly secrets set \
  ZZZZOPS_APP_ID="<app-id>" \
  ZZZZOPS_APP_PRIVATE_KEY="$(cat path/to/private-key.pem)" \
  ZZZZOPS_WEBHOOK_SECRET="<webhook-secret>"
```

## 3. Build & Deploy (Fly.io)

Deployment uses [`fly.toml`](../fly.toml) and [`crates/zzzzops-app/Dockerfile`](../crates/zzzzops-app/Dockerfile):

```sh
fly deploy
```

### Verify Deployment

Confirm the health endpoint returns `{"ok":true}` and verify the deployed image digest matches the expected build:

```sh
curl -sf https://<host>/health
fly status
```

## 4. End-to-End Acceptance Checklist

1. Install the GitHub App on a fresh public repository.
2. Confirm the onboarding PR appears; merge it and add the `NVIDIA_API_KEY` repository secret.
3. Open an Issue from a second GitHub account.
4. Confirm a PR authored by `zzzzops[bot]` is opened, repository CI runs on it, the status comment reports ready, and the PR is **not** auto-merged.
5. Push a commit to that PR as a human user; confirm `zzzzops` re-runs once and does not loop.

## 5. Release & Marketplace Checklist

- Tag the release (`v0.3.0`) and confirm release artifacts and SHA-256 checksums exist via the GitHub Releases API.
- List the App on GitHub Marketplace (free plan) once end-to-end acceptance passes.
