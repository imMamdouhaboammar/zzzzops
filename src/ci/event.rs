//! Pure GitHub Actions webhook payload classification (`classify`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrLink {
    pub number: u64,
    pub head_sha: String,
    pub head_repo: String,
    pub head_ref: String,
    pub base_ref: String,
    pub is_fork: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiEvent {
    IssueOpened {
        number: u64,
        title: String,
        body: String,
        author: String,
    },
    PrUpdated {
        pr: PrLink,
        author: String,
    },
    PrReviewRequested {
        pr: PrLink,
        review_id: u64,
        review_body: String,
        reviewer: String,
    },
    Command {
        number: u64,
        is_pr: bool,
        text: String,
    },
    Ignore {
        reason: &'static str,
    },
}

/// Classifies a GitHub Actions event name + JSON payload into a deterministic `CiEvent`.
pub fn classify(event_name: &str, payload: &Value, bot_login: &str) -> CiEvent {
    let sender_login = payload
        .get("sender")
        .and_then(|s| s.get("login"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let sender_type = payload
        .get("sender")
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if (!bot_login.is_empty() && sender_login == bot_login)
        || sender_type.eq_ignore_ascii_case("Bot")
    {
        return CiEvent::Ignore {
            reason: "bot_actor",
        };
    }

    if event_name == "pull_request_target" {
        if let Some(head_ref) = payload
            .get("pull_request")
            .and_then(|p| p.get("head"))
            .and_then(|h| h.get("ref"))
            .and_then(Value::as_str)
        {
            if head_ref.starts_with("zzzops/") || head_ref.starts_with("zzzzops/") {
                return CiEvent::Ignore {
                    reason: "own_branch",
                };
            }
        }
    }

    if has_skip_label(payload) {
        return CiEvent::Ignore {
            reason: "skip_label",
        };
    }

    let action = payload.get("action").and_then(Value::as_str).unwrap_or("");

    match event_name {
        "issues" if matches!(action, "opened" | "reopened") => {
            let Some((issue, number)) = extract_issue(payload) else {
                return CiEvent::Ignore {
                    reason: "unsupported_event",
                };
            };
            let title = issue
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let body = issue
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let author = issue
                .get("user")
                .and_then(|u| u.get("login"))
                .and_then(Value::as_str)
                .unwrap_or(sender_login)
                .to_string();
            CiEvent::IssueOpened {
                number,
                title,
                body,
                author,
            }
        }
        "pull_request_target"
            if matches!(
                action,
                "opened" | "synchronize" | "reopened" | "ready_for_review"
            ) =>
        {
            let Some((pr, author)) = extract_pr_link(payload, sender_login) else {
                return CiEvent::Ignore {
                    reason: "unsupported_event",
                };
            };
            CiEvent::PrUpdated { pr, author }
        }
        "pull_request_review" if action == "submitted" => {
            let review_state = payload
                .get("review")
                .and_then(|r| r.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !review_state.eq_ignore_ascii_case("changes_requested") {
                return CiEvent::Ignore {
                    reason: "unsupported_event",
                };
            }
            let Some((pr, _author)) = extract_pr_link(payload, sender_login) else {
                return CiEvent::Ignore {
                    reason: "unsupported_event",
                };
            };
            let review_id = payload
                .get("review")
                .and_then(|r| r.get("id"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let review_body = payload
                .get("review")
                .and_then(|r| r.get("body"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let reviewer = payload
                .get("review")
                .and_then(|r| r.get("user"))
                .and_then(|u| u.get("login"))
                .and_then(Value::as_str)
                .unwrap_or(sender_login)
                .to_string();
            CiEvent::PrReviewRequested {
                pr,
                review_id,
                review_body,
                reviewer,
            }
        }
        "issue_comment" if action == "created" => {
            let body = payload
                .get("comment")
                .and_then(|c| c.get("body"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(rest) = body.trim_start().strip_prefix("/zzzzops ") else {
                return CiEvent::Ignore {
                    reason: "unsupported_event",
                };
            };
            let Some((issue, number)) = extract_issue(payload) else {
                return CiEvent::Ignore {
                    reason: "unsupported_event",
                };
            };
            let is_pr = issue.get("pull_request").is_some_and(|v| !v.is_null());
            CiEvent::Command {
                number,
                is_pr,
                text: rest.trim().to_string(),
            }
        }
        _ => CiEvent::Ignore {
            reason: "unsupported_event",
        },
    }
}

fn extract_pr_link(payload: &Value, sender_login: &str) -> Option<(PrLink, String)> {
    let pr_obj = payload.get("pull_request")?;
    let number = pr_obj
        .get("number")
        .and_then(Value::as_u64)
        .or_else(|| payload.get("number").and_then(Value::as_u64))
        .unwrap_or(0);
    let head_sha = pr_obj
        .get("head")
        .and_then(|h| h.get("sha"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if number == 0 || head_sha.is_empty() {
        return None;
    }
    let head_ref = pr_obj
        .get("head")
        .and_then(|h| h.get("ref"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let head_repo_val = pr_obj.get("head").and_then(|h| h.get("repo"));
    let head_repo = head_repo_val
        .and_then(|r| r.get("full_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let base_ref = pr_obj
        .get("base")
        .and_then(|b| b.get("ref"))
        .and_then(Value::as_str)
        .unwrap_or("main")
        .to_string();
    let base_repo = pr_obj
        .get("base")
        .and_then(|b| b.get("repo"))
        .and_then(|r| r.get("full_name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let fork_flag = head_repo_val
        .and_then(|r| r.get("fork"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let deleted_fork = matches!(head_repo_val, Some(Value::Null));
    let repo_mismatch = !head_repo.is_empty() && !base_repo.is_empty() && head_repo != base_repo;
    let is_fork = deleted_fork || repo_mismatch || fork_flag;
    let url = pr_obj
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let author = pr_obj
        .get("user")
        .and_then(|u| u.get("login"))
        .and_then(Value::as_str)
        .unwrap_or(sender_login)
        .to_string();

    Some((
        PrLink {
            number,
            head_sha,
            head_repo,
            head_ref,
            base_ref,
            is_fork,
            url,
        },
        author,
    ))
}

fn extract_issue(payload: &Value) -> Option<(&Value, u64)> {
    let issue = payload.get("issue")?;
    let number = issue
        .get("number")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)?;
    Some((issue, number))
}

fn has_skip_label(payload: &Value) -> bool {
    for key in ["issue", "pull_request"] {
        if let Some(labels) = payload
            .get(key)
            .and_then(|obj| obj.get("labels"))
            .and_then(Value::as_array)
        {
            if labels
                .iter()
                .any(|l| l.get("name").and_then(Value::as_str) == Some("zzzzops:skip"))
            {
                return true;
            }
        }
    }
    false
}
