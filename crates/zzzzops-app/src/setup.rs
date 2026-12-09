//! GitHub App landing (`GET /`) and Setup URL (`GET /setup`) branded onboarding page.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::response::Html;

use crate::github::{validate_repo_full_name, OnboardingPr};
use crate::onboarding::WORKFLOW_YAML;
use crate::problem::ProblemDetails;
use crate::AppState;

/// Escape HTML special characters so untrusted strings and YAML render safely inside HTML elements and attributes.
pub fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_safe_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Axum handler for `GET /` (public product landing page).
pub async fn handle_index() -> Html<String> {
    Html(render_setup_html(&[], false))
}

/// Axum handler for `GET /setup` (GitHub App post-install Setup URL).
pub async fn handle_setup(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Html<String>, ProblemDetails> {
    let installation_id = match params.get("installation_id").map(String::as_str) {
        None | Some("") => None,
        Some(raw) => {
            let parsed = raw
                .parse::<u64>()
                .ok()
                .filter(|&id| id > 0)
                .ok_or_else(|| {
                    ProblemDetails::bad_request(
                        "invalid installation_id: expected positive integer",
                    )
                })?;
            Some(parsed)
        }
    };

    let prs = match installation_id {
        Some(id) => {
            let cached = state.onboarding.list(id);
            if !cached.is_empty() {
                cached
            } else {
                match state.github.installation_onboarding_prs(id).await {
                    Ok(fetched) => fetched,
                    Err(err) => {
                        eprintln!(
                            "setup: failed to look up onboarding PRs for installation_id={id}: {err}"
                        );
                        Vec::new()
                    }
                }
            }
        }
        None => Vec::new(),
    };

    Ok(Html(render_setup_html(&prs, true)))
}

fn render_setup_html(prs: &[OnboardingPr], is_setup: bool) -> String {
    let escaped_yaml = html_escape(WORKFLOW_YAML);
    let pr_section = render_pr_section(prs);
    let page_title = if is_setup {
        "zzzzops — Setup & Onboarding"
    } else {
        "zzzzops — Autonomous Git-Native Software Factory for GitHub"
    };

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{page_title}</title>
  <style>
    :root {{
      --bg: #070a12;
      --surface: #0d1322;
      --surface-2: #121a2e;
      --border: #1e293b;
      --text: #f8fafc;
      --muted: #cbd5e1;
      --dim: #94a3b8;
      --accent: #ff7a18;
      --accent-2: #e11d48;
      --green: #4ade80;
      --blue: #60a5fa;
    }}
    * {{ box-sizing: border-box; }}
    body {{
      margin: 0;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Inter, Helvetica, Arial, sans-serif;
      background: radial-gradient(circle at 15% 0%, rgba(255, 106, 0, 0.14), transparent 42%), var(--bg);
      color: var(--text);
      line-height: 1.65;
      -webkit-font-smoothing: antialiased;
    }}
    .wrap {{
      max-width: 920px;
      margin: 0 auto;
      padding: 40px 20px 80px;
    }}
    header {{
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 16px;
      flex-wrap: wrap;
      padding-bottom: 32px;
      border-bottom: 1px solid var(--border);
    }}
    .brand {{
      display: flex;
      align-items: center;
      gap: 14px;
      text-decoration: none;
      color: var(--text);
    }}
    .brand-name {{
      font-size: 24px;
      font-weight: 800;
      letter-spacing: -0.03em;
    }}
    .nav-actions {{
      display: flex;
      gap: 10px;
      flex-wrap: wrap;
    }}
    .btn {{
      display: inline-block;
      padding: 10px 18px;
      border-radius: 10px;
      font-weight: 600;
      font-size: 14px;
      text-decoration: none;
      transition: transform 0.15s ease, opacity 0.15s ease;
    }}
    .btn:hover {{ opacity: 0.92; transform: translateY(-1px); }}
    .btn-primary {{
      background: linear-gradient(135deg, var(--accent), var(--accent-2));
      color: #ffffff;
    }}
    .btn-ghost {{
      background: var(--surface);
      border: 1px solid var(--border);
      color: var(--text);
    }}
    .hero {{
      padding: 44px 0 28px;
    }}
    .hero h1 {{
      margin: 0 0 14px;
      font-size: clamp(30px, 5vw, 44px);
      line-height: 1.15;
      letter-spacing: -0.03em;
    }}
    .hero p {{
      margin: 0 0 22px;
      font-size: 18px;
      color: var(--muted);
      max-width: 700px;
    }}
    .pills {{
      display: flex;
      gap: 10px;
      flex-wrap: wrap;
    }}
    .pill {{
      font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      font-size: 12px;
      font-weight: 600;
      padding: 5px 12px;
      border-radius: 999px;
      background: var(--surface-2);
      border: 1px solid var(--border);
      color: var(--muted);
    }}
    .grid {{
      display: grid;
      grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
      gap: 16px;
      margin: 28px 0;
    }}
    .card {{
      background: var(--surface);
      border: 1px solid var(--border);
      border-radius: 14px;
      padding: 20px 22px;
    }}
    .card h2, .card h3 {{
      margin: 0 0 10px;
      font-size: 18px;
      letter-spacing: -0.01em;
    }}
    .card p {{
      margin: 0;
      color: var(--muted);
      font-size: 14.5px;
    }}
    section {{
      margin-top: 32px;
    }}
    h2 {{
      font-size: 22px;
      letter-spacing: -0.02em;
      margin: 0 0 12px;
    }}
    ol, ul {{
      padding-left: 22px;
      color: var(--muted);
    }}
    li {{ margin-bottom: 8px; }}
    code {{
      font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      font-size: 0.88em;
      background: var(--surface-2);
      color: #fdba74;
      padding: 2px 6px;
      border-radius: 5px;
    }}
    pre {{
      background: #0a0f1d;
      border: 1px solid var(--border);
      border-radius: 12px;
      padding: 18px;
      overflow-x: auto;
      font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      font-size: 13px;
      line-height: 1.5;
      color: #e2e8f0;
    }}
    pre code {{ background: none; color: inherit; padding: 0; }}
    table {{
      width: 100%;
      border-collapse: collapse;
      font-size: 14px;
      background: var(--surface);
      border: 1px solid var(--border);
      border-radius: 12px;
      overflow: hidden;
    }}
    th, td {{
      text-align: left;
      padding: 10px 14px;
      border-bottom: 1px solid var(--border);
    }}
    th {{
      background: var(--surface-2);
      color: var(--text);
      font-weight: 600;
    }}
    td {{ color: var(--muted); }}
    a {{ color: var(--blue); }}
    footer {{
      margin-top: 56px;
      padding-top: 24px;
      border-top: 1px solid var(--border);
      color: var(--dim);
      font-size: 13px;
      display: flex;
      justify-content: space-between;
      flex-wrap: wrap;
      gap: 12px;
    }}
  </style>
</head>
<body>
  <div class="wrap">
    <header>
      <a class="brand" href="/">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="36" height="36" aria-hidden="true">
          <rect width="512" height="512" rx="112" fill="#0B0F19" stroke="#263147" stroke-width="14"/>
          <path d="M124 148 H388 L124 364 H388" fill="none" stroke="#FF7A18" stroke-width="48" stroke-linecap="round" stroke-linejoin="round"/>
          <circle cx="124" cy="148" r="24" fill="#0B0F19" stroke="#FFB26B" stroke-width="12"/>
          <circle cx="388" cy="148" r="24" fill="#0B0F19" stroke="#FF7A18" stroke-width="12"/>
          <circle cx="124" cy="364" r="24" fill="#0B0F19" stroke="#FF5500" stroke-width="12"/>
          <circle cx="388" cy="364" r="24" fill="#0B0F19" stroke="#FB7185" stroke-width="12"/>
        </svg>
        <span class="brand-name">zzzzops</span>
      </a>
      <div class="nav-actions">
        <a class="btn btn-ghost" href="https://github.com/imMamdouhaboammar/zzzzops" rel="noopener noreferrer">GitHub Repo</a>
        <a class="btn btn-primary" href="https://github.com/apps/zzzzops/installations/new" rel="noopener noreferrer">Install on GitHub</a>
      </div>
    </header>

    <div class="hero">
      <h1>Autonomous Git-Native Software Factory for GitHub Issues &amp; PRs</h1>
      <p>Install <strong>zzzzops</strong> on any repository. Every Issue and Pull Request is designed, implemented, tested, reviewed, and repaired inside your own GitHub Actions runner until completely mergeable — while always leaving the final Merge click to you.</p>
      <div class="pills">
        <span class="pill">Any AI Provider (BYOK)</span>
        <span class="pill">Never Auto-Merges</span>
        <span class="pill">Zero-Trust Sandbox + Key Proxy</span>
        <span class="pill">Reads AGENTS.md &amp; Repo Skills</span>
      </div>
    </div>

    <div class="grid">
      <div class="card">
        <h3>1. Merge Onboarding PR</h3>
        <p>When you install <strong>zzzzops</strong>, it automatically opens a <code>Set up zzzzops</code> pull request adding <code>.github/workflows/zzzzops.yml</code> and <code>.zzzops/</code>.</p>
      </div>
      <div class="card">
        <h3>2. Add Your API Key Secret</h3>
        <p>Add <code>NVIDIA_API_KEY</code> (or any provider key such as OpenAI, Claude, OpenRouter, DeepSeek, Kimi, MiniMax, OpenCode) in <strong>Settings &rarr; Secrets and variables &rarr; Actions</strong>.</p>
      </div>
      <div class="card">
        <h3>3. Open Issues &amp; Merge Clean PRs</h3>
        <p><strong>zzzzops</strong> automatically plans, edits, runs tests, fixes failing CI checks, and stops at <code>approve_merge</code> with a full QualityLayer status report.</p>
      </div>
    </div>

    <section class="card">
      <h2>Onboarding Pull Requests</h2>
      {pr_section}
    </section>

    <section>
      <h2>Default Workflow (<code>.github/workflows/zzzzops.yml</code>)</h2>
      <pre><code>{escaped_yaml}</code></pre>
    </section>

    <section>
      <h2>Use Any AI Provider (BYOK)</h2>
      <p style="color: var(--muted);">Your API key never enters the untrusted agent sandbox — it stays inside a localhost-only key proxy. Switch providers anytime by setting <code>provider</code> and <code>api-key</code>:</p>
      <table>
        <thead>
          <tr><th>Provider</th><th><code>provider</code> Value</th><th>Default Model</th></tr>
        </thead>
        <tbody>
          <tr><td>NVIDIA Build (default)</td><td><code>nvidia</code></td><td><code>nvidia/nemotron-3.5-super-vl-120b-a12b</code></td></tr>
          <tr><td>OpenAI / Codex</td><td><code>openai</code> / <code>codex</code></td><td><code>gpt-5.3-codex</code></td></tr>
          <tr><td>Anthropic Claude</td><td><code>anthropic</code> / <code>claude</code></td><td><code>claude-sonnet-4-5</code></td></tr>
          <tr><td>OpenRouter</td><td><code>openrouter</code></td><td><code>anthropic/claude-sonnet-4.5</code></td></tr>
          <tr><td>OpenCode API</td><td><code>opencode</code></td><td><code>claude-sonnet-4-5</code></td></tr>
          <tr><td>MiniMax</td><td><code>minimax</code></td><td><code>MiniMax-M2.5</code></td></tr>
          <tr><td>Kimi / Moonshot</td><td><code>kimi</code> / <code>moonshot</code></td><td><code>kimi-k2.5</code></td></tr>
          <tr><td>DeepSeek</td><td><code>deepseek</code></td><td><code>deepseek-chat</code></td></tr>
          <tr><td>Google Gemini</td><td><code>gemini</code></td><td><code>gemini-2.5-pro</code></td></tr>
          <tr><td>Any OpenAI / Anthropic API</td><td><code>custom</code> + <code>api-base-url</code></td><td>Your custom model</td></tr>
        </tbody>
      </table>
    </section>

    <footer>
      <span>zzzzops &mdash; Apache-2.0 Open Source</span>
      <span><a href="https://github.com/imMamdouhaboammar/zzzzops/blob/main/docs/github-app.md" rel="noopener noreferrer">Operator Runbook</a> &middot; <a href="/health">Gateway Health</a></span>
    </footer>
  </div>
</body>
</html>
"##
    )
}

fn render_pr_section(prs: &[OnboardingPr]) -> String {
    if prs.is_empty() {
        return "<p>Check the <strong>Pull requests</strong> tab in your installed repositories for the <code>Set up zzzzops</code> pull request.</p>".to_string();
    }

    let mut items = String::from("<ul>");
    for pr in prs {
        let repo_escaped = html_escape(&pr.repo);
        let pr_link = if is_safe_http_url(&pr.url) {
            let url_escaped = html_escape(&pr.url);
            format!(r#"<a href="{url_escaped}" rel="noopener noreferrer">{repo_escaped} &mdash; Set up zzzzops</a>"#)
        } else {
            format!("{repo_escaped} (invalid PR URL)")
        };
        let secrets_link = if validate_repo_full_name(&pr.repo).is_ok() {
            let secrets_url = format!(
                "https://github.com/{}/settings/secrets/actions/new",
                pr.repo
            );
            let secrets_escaped = html_escape(&secrets_url);
            format!(r#" &middot; <a href="{secrets_escaped}" rel="noopener noreferrer">Add API key secret</a>"#)
        } else {
            String::new()
        };
        items.push_str(&format!("<li>{pr_link}{secrets_link}</li>"));
    }
    items.push_str("</ul>");
    items
}
