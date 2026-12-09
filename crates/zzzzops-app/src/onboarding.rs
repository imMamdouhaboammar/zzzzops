//! Automated repository onboarding: branch creation, `.zzzops/` + workflow commits, and PR creation.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use crate::github::{
    validate_repo_full_name, CreateBranchOutcome, GitHubApi, GitHubError, OnboardingPr,
};

pub const WORKFLOW_PATH: &str = ".github/workflows/zzzzops.yml";
pub const WORKFLOW_YAML: &str = include_str!("../../../templates/github/zzzzops.yml");
pub const ONBOARDING_BRANCH: &str = "zzzzops/onboarding";
pub const ONBOARDING_PR_TITLE: &str = "Set up zzzzops";
pub const MAX_ONBOARDING_INSTALLATIONS: usize = 10_000;

const DEFAULT_ZOPS_GITIGNORE: &str = "worktrees/\nruntime/\ncache/\nmemory/\n*.tmp\n*.lock\n";

/// A compile-time embedded file committed during repository onboarding.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedFile {
    pub path: &'static str,
    pub content: &'static str,
}

/// Complete default `.zzzops/` configuration and prompt pack embedded via `include_str!`.
pub const DEFAULT_FILES: &[EmbeddedFile] = &[
    EmbeddedFile {
        path: ".zzzops/POLICY.json",
        content: include_str!("../../../templates/default/POLICY.json"),
    },
    EmbeddedFile {
        path: ".zzzops/workflow.json",
        content: include_str!("../../../templates/default/workflow.json"),
    },
    EmbeddedFile {
        path: ".zzzops/.gitignore",
        content: DEFAULT_ZOPS_GITIGNORE,
    },
    EmbeddedFile {
        path: ".zzzops/prompts/approve_design.md",
        content: include_str!("../../../templates/default/prompts/approve_design.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/approve_finish.md",
        content: include_str!("../../../templates/default/prompts/approve_finish.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/approve_forward_port.md",
        content: include_str!("../../../templates/default/prompts/approve_forward_port.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/approve_merge.md",
        content: include_str!("../../../templates/default/prompts/approve_merge.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/approve_start.md",
        content: include_str!("../../../templates/default/prompts/approve_start.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/design.md",
        content: include_str!("../../../templates/default/prompts/design.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/filter.md",
        content: include_str!("../../../templates/default/prompts/filter.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/implement.md",
        content: include_str!("../../../templates/default/prompts/implement.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_adversary.md",
        content: include_str!("../../../templates/default/prompts/lens_adversary.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_compliance.md",
        content: include_str!("../../../templates/default/prompts/lens_compliance.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_concurrency.md",
        content: include_str!("../../../templates/default/prompts/lens_concurrency.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_correctness.md",
        content: include_str!("../../../templates/default/prompts/lens_correctness.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_craft.md",
        content: include_str!("../../../templates/default/prompts/lens_craft.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_experience.md",
        content: include_str!("../../../templates/default/prompts/lens_experience.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_intent.md",
        content: include_str!("../../../templates/default/prompts/lens_intent.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_missing.md",
        content: include_str!("../../../templates/default/prompts/lens_missing.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_rollout.md",
        content: include_str!("../../../templates/default/prompts/lens_rollout.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_simplicity.md",
        content: include_str!("../../../templates/default/prompts/lens_simplicity.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_tests.md",
        content: include_str!("../../../templates/default/prompts/lens_tests.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/lens_truth.md",
        content: include_str!("../../../templates/default/prompts/lens_truth.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/pr_repair.md",
        content: include_str!("../../../templates/default/prompts/pr_repair.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/review.md",
        content: include_str!("../../../templates/default/prompts/review.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/review_scaffold.md",
        content: include_str!("../../../templates/default/prompts/review_scaffold.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/review_tests.md",
        content: include_str!("../../../templates/default/prompts/review_tests.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/scaffold.md",
        content: include_str!("../../../templates/default/prompts/scaffold.md"),
    },
    EmbeddedFile {
        path: ".zzzops/prompts/test_design.md",
        content: include_str!("../../../templates/default/prompts/test_design.md"),
    },
];

/// Result of attempting to onboard a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnboardOutcome {
    Opened(String),
    AlreadyConfigured,
    AlreadyPending,
}

/// Bounded in-memory index of onboarding PRs opened per GitHub App installation.
pub struct OnboardingStore {
    max_installations: usize,
    inner: Mutex<OnboardingStoreInner>,
}

struct OnboardingStoreInner {
    by_installation: HashMap<u64, Vec<OnboardingPr>>,
    order: VecDeque<u64>,
}

impl Default for OnboardingStore {
    fn default() -> Self {
        Self::new(MAX_ONBOARDING_INSTALLATIONS)
    }
}

impl OnboardingStore {
    pub fn new(max_installations: usize) -> Self {
        Self {
            max_installations,
            inner: Mutex::new(OnboardingStoreInner {
                by_installation: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    pub fn record(&self, installation_id: u64, repo: String, url: String) {
        if self.max_installations == 0 {
            return;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if !inner.by_installation.contains_key(&installation_id) {
            while inner.by_installation.len() >= self.max_installations {
                if let Some(oldest) = inner.order.pop_front() {
                    inner.by_installation.remove(&oldest);
                } else {
                    break;
                }
            }
            inner.order.push_back(installation_id);
        }

        let entry = inner.by_installation.entry(installation_id).or_default();
        if let Some(existing) = entry.iter_mut().find(|item| item.repo == repo) {
            existing.url = url;
        } else {
            entry.push(OnboardingPr { repo, url });
        }
    }

    pub fn list(&self, installation_id: u64) -> Vec<OnboardingPr> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .by_installation
            .get(&installation_id)
            .cloned()
            .unwrap_or_default()
    }
}

/// Build the onboarding pull request description for `repo`.
pub fn onboarding_pr_body(repo: &str) -> String {
    format!(
        "This PR sets up [zzzzops](https://github.com/imMamdouhaboammar/zzzzops) for `{repo}`.\n\n\
        ## Next steps\n\n\
        1. **Merge this pull request** to add `.github/workflows/zzzzops.yml` and the default `.zzzops/` policy, workflow graph, and prompts.\n\
        2. **Add the `NVIDIA_API_KEY` repository secret** at https://github.com/{repo}/settings/secrets/actions/new.\n"
    )
}

/// Onboard a repository by opening a setup PR with `.github/workflows/zzzzops.yml` and `.zzzops/` defaults.
pub async fn onboard(github: &dyn GitHubApi, repo: &str) -> Result<OnboardOutcome, GitHubError> {
    validate_repo_full_name(repo)?;

    let base_branch = github.default_branch(repo).await?;
    if github
        .file_exists(repo, &base_branch, WORKFLOW_PATH)
        .await?
    {
        return Ok(OnboardOutcome::AlreadyConfigured);
    }

    if github
        .create_branch(repo, ONBOARDING_BRANCH, &base_branch)
        .await?
        == CreateBranchOutcome::AlreadyExists
    {
        return Ok(OnboardOutcome::AlreadyPending);
    }

    github
        .put_file(
            repo,
            ONBOARDING_BRANCH,
            WORKFLOW_PATH,
            WORKFLOW_YAML,
            "chore(zzzzops): add GitHub Actions workflow",
        )
        .await?;

    for file in DEFAULT_FILES {
        let content = if file.path == ".zzzops/POLICY.json" && base_branch != "main" {
            file.content.replace(
                "\"integration_branch\": \"main\"",
                &format!("\"integration_branch\": \"{base_branch}\""),
            )
        } else {
            file.content.to_string()
        };
        github
            .put_file(
                repo,
                ONBOARDING_BRANCH,
                file.path,
                &content,
                &format!("chore(zzzzops): add {}", file.path),
            )
            .await?;
    }

    let body = onboarding_pr_body(repo);
    let url = github
        .open_pr(
            repo,
            ONBOARDING_PR_TITLE,
            ONBOARDING_BRANCH,
            &base_branch,
            &body,
        )
        .await?;

    Ok(OnboardOutcome::Opened(url))
}
