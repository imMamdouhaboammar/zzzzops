//! GitHub App Setup URL (`GET /setup`) static onboarding instructions page.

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

/// Axum handler for `GET /setup`.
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

    Ok(Html(render_setup_html(&prs)))
}

fn render_setup_html(prs: &[OnboardingPr]) -> String {
    let escaped_yaml = html_escape(WORKFLOW_YAML);
    let pr_section = render_pr_section(prs);

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>zzzzops Setup</title>
  <style>
    body {{
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Helvetica, Arial, sans-serif;
      max-width: 760px;
      margin: 48px auto;
      padding: 0 20px;
      line-height: 1.6;
      color: #1f2328;
      background: #ffffff;
    }}
    h1, h2 {{ line-height: 1.25; }}
    code {{
      font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      font-size: 0.9em;
      background: #f6f8fa;
      padding: 2px 5px;
      border-radius: 4px;
    }}
    pre {{
      background: #f6f8fa;
      border: 1px solid #d0d7de;
      border-radius: 6px;
      padding: 16px;
      overflow-x: auto;
      font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      font-size: 13px;
      line-height: 1.45;
    }}
    pre code {{ background: none; padding: 0; }}
    a {{ color: #0969da; }}
    ol, ul {{ padding-left: 22px; }}
  </style>
</head>
<body>
  <h1>zzzzops Setup</h1>
  <p>Complete these two steps to activate autonomous issue and pull request workflows:</p>
  <ol>
    <li><strong>Merge the onboarding pull request</strong> opened by <code>zzzzops</code> to add <code>.github/workflows/zzzzops.yml</code> and the default <code>.zzzops/</code> configuration.</li>
    <li><strong>Add the <code>NVIDIA_API_KEY</code> repository secret</strong> in your repository's <strong>Settings &rarr; Secrets and variables &rarr; Actions</strong>.</li>
  </ol>
{pr_section}
  <h2>Workflow (<code>.github/workflows/zzzzops.yml</code>)</h2>
  <pre><code>{escaped_yaml}</code></pre>
</body>
</html>
"#
    )
}

fn render_pr_section(prs: &[OnboardingPr]) -> String {
    if prs.is_empty() {
        return "  <h2>Onboarding Pull Requests</h2>\n  <p>Check the <strong>Pull requests</strong> tab in your installed repositories for the <code>Set up zzzzops</code> pull request.</p>\n".to_string();
    }

    let mut items = String::new();
    for pr in prs {
        let escaped_repo = html_escape(&pr.repo);
        let pr_link = if is_safe_http_url(&pr.url) {
            let escaped_url = html_escape(&pr.url);
            format!("<a href=\"{escaped_url}\">{escaped_url}</a>")
        } else {
            "<em>PR URL unavailable</em>".to_string()
        };

        let secret_link = if validate_repo_full_name(&pr.repo).is_ok() {
            let secret_url = format!(
                "https://github.com/{}/settings/secrets/actions/new",
                pr.repo
            );
            let escaped_secret_url = html_escape(&secret_url);
            format!(" &mdash; <a href=\"{escaped_secret_url}\">Add NVIDIA_API_KEY secret</a>")
        } else {
            String::new()
        };

        items.push_str(&format!(
            "    <li><strong>{escaped_repo}</strong>: {pr_link}{secret_link}</li>\n"
        ));
    }

    format!("  <h2>Onboarding Pull Requests</h2>\n  <ul>\n{items}  </ul>\n")
}
