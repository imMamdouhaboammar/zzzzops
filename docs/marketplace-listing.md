# zzzzops — GitHub Marketplace Listing Kit

Copy-ready fields for **GitHub App Settings → Marketplace** (`https://github.com/settings/apps/zzzzops`).

## App Identity & Visual Assets

- **App Name:** `zzzzops`
- **Avatar / Logo File:** `assets/zzzzops-logo.png` (512×512 PNG)
- **Badge Background Color:** `#0B0F19`
- **Homepage URL:** `https://zzzzops-app.fly.dev`
- **Setup URL:** `https://zzzzops-app.fly.dev/setup`
- **Webhook URL:** `https://zzzzops-app.fly.dev/webhook`
- **Support / Documentation URL:** `https://github.com/imMamdouhaboammar/zzzzops/blob/main/docs/github-app.md`
- **Privacy Policy:** `zzzzops` does not store repository source code or AI API keys on external servers. All code execution happens inside your repository's GitHub Actions runner; your BYOK API key stays in your repository's GitHub Actions secrets and a localhost-only proxy.

## Categories

- **Primary Category:** `Code quality` (or `Continuous integration`)
- **Secondary Category:** `Project management`

## Short Description (<= 100 chars)

```text
Autonomous Git-native AI software factory for Issues & PRs. Any AI provider, never auto-merges.
```

## Detailed Description (Markdown)

```markdown
**zzzzops** is an autonomous, Git-native software factory that turns GitHub Issues into reviewed, tested, CI-green Pull Requests — and automatically repairs failing CI checks or merge conflicts on open PRs — **entirely inside your own GitHub Actions runner**.

### Why teams choose zzzzops

- **Works End-to-End, Stops Before Merge:** Every Issue goes through design, adversarial review, implementation, test execution, and real GitHub CI mergeability gating. `zzzzops` always stops at `approve_merge` so maintainers keep full control of the Merge button.
- **Bring Any AI Provider (BYOK):** Use **NVIDIA Build**, **OpenAI / Codex**, **Anthropic Claude**, **OpenRouter**, **OpenCode**, **MiniMax**, **Kimi / Moonshot**, **DeepSeek**, **Google Gemini**, **Groq**, **Together**, **xAI**, or any custom OpenAI/Anthropic-compatible API.
- **Follows Your Repo's Exact Rules & Skills:** Automatically discovers and follows `AGENTS.md`, `CLAUDE.md`, `.cursor/rules/*`, `.agents/skills/*/SKILL.md`, and project manifests (`package.json`, `Cargo.toml`, `pyproject.toml`, `go.mod`).
- **Zero-Trust Security Architecture:**
  - Runs untrusted code and tools under an isolated OS user (`zzzzops-sandbox`).
  - API keys never enter the agent environment — they stay inside a localhost-only Key Proxy (`127.0.0.1`).
  - Uses short-lived, repository-scoped GitHub App tokens minted via Actions OIDC (without `workflows` write permission) and auto-refreshed for long-running tasks.
- **Zero External Hosting Cost:** Runs on your repository's GitHub Actions runners (free for public repositories). Control runner specs (`ubuntu-latest`, larger GitHub runners, or `self-hosted`) directly from `.github/workflows/zzzzops.yml`.

### 60-Second Setup

1. Install **zzzzops** on your repository.
2. Merge the automatic `Set up zzzzops` onboarding Pull Request.
3. Add your AI API key (e.g., `NVIDIA_API_KEY`, `ANTHROPIC_API_KEY`, or `OPENAI_API_KEY`) in **Settings → Secrets and variables → Actions**.
4. Open an Issue or PR — `zzzzops` handles the rest.
```

## Pricing Plan

- **Plan Name:** `Free (Open Source — BYOK)`
- **Price:** `$0 / month`
- **Bullets:**
  - Unlimited public & private repositories (runs on your own GitHub Actions runners)
  - Bring your own API key from 12+ AI providers or any custom endpoint
  - Full autonomous DAG (design, review, implement, test, CI self-heal)
  - Zero-trust sandbox isolation & human-only merge gate
