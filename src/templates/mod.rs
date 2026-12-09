//! Compile-time embedded default `.zzzops` templates for `zzzzops bootstrap`.

/// A single template file embedded into the static binary.
#[derive(Debug, Clone, Copy)]
pub struct TemplateFile {
    pub rel_path: &'static str,
    pub content: &'static str,
}

pub const DEFAULT_GITIGNORE: &str = "worktrees/\nruntime/\ncache/\nmemory/\n*.tmp\n*.lock\n";

/// Complete default `.zzzops/` file set embedded via `include_str!`.
pub const DEFAULT_TEMPLATES: &[TemplateFile] = &[
    TemplateFile {
        rel_path: "POLICY.json",
        content: include_str!("../../templates/default/POLICY.json"),
    },
    TemplateFile {
        rel_path: "workflow.json",
        content: include_str!("../../templates/default/workflow.json"),
    },
    TemplateFile {
        rel_path: ".gitignore",
        content: DEFAULT_GITIGNORE,
    },
    TemplateFile {
        rel_path: "prompts/approve_design.md",
        content: include_str!("../../templates/default/prompts/approve_design.md"),
    },
    TemplateFile {
        rel_path: "prompts/approve_finish.md",
        content: include_str!("../../templates/default/prompts/approve_finish.md"),
    },
    TemplateFile {
        rel_path: "prompts/approve_forward_port.md",
        content: include_str!("../../templates/default/prompts/approve_forward_port.md"),
    },
    TemplateFile {
        rel_path: "prompts/approve_merge.md",
        content: include_str!("../../templates/default/prompts/approve_merge.md"),
    },
    TemplateFile {
        rel_path: "prompts/approve_start.md",
        content: include_str!("../../templates/default/prompts/approve_start.md"),
    },
    TemplateFile {
        rel_path: "prompts/design.md",
        content: include_str!("../../templates/default/prompts/design.md"),
    },
    TemplateFile {
        rel_path: "prompts/filter.md",
        content: include_str!("../../templates/default/prompts/filter.md"),
    },
    TemplateFile {
        rel_path: "prompts/implement.md",
        content: include_str!("../../templates/default/prompts/implement.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_adversary.md",
        content: include_str!("../../templates/default/prompts/lens_adversary.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_compliance.md",
        content: include_str!("../../templates/default/prompts/lens_compliance.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_concurrency.md",
        content: include_str!("../../templates/default/prompts/lens_concurrency.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_correctness.md",
        content: include_str!("../../templates/default/prompts/lens_correctness.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_craft.md",
        content: include_str!("../../templates/default/prompts/lens_craft.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_experience.md",
        content: include_str!("../../templates/default/prompts/lens_experience.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_intent.md",
        content: include_str!("../../templates/default/prompts/lens_intent.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_missing.md",
        content: include_str!("../../templates/default/prompts/lens_missing.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_rollout.md",
        content: include_str!("../../templates/default/prompts/lens_rollout.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_simplicity.md",
        content: include_str!("../../templates/default/prompts/lens_simplicity.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_tests.md",
        content: include_str!("../../templates/default/prompts/lens_tests.md"),
    },
    TemplateFile {
        rel_path: "prompts/lens_truth.md",
        content: include_str!("../../templates/default/prompts/lens_truth.md"),
    },
    TemplateFile {
        rel_path: "prompts/pr_repair.md",
        content: include_str!("../../templates/default/prompts/pr_repair.md"),
    },
    TemplateFile {
        rel_path: "prompts/review.md",
        content: include_str!("../../templates/default/prompts/review.md"),
    },
    TemplateFile {
        rel_path: "prompts/review_scaffold.md",
        content: include_str!("../../templates/default/prompts/review_scaffold.md"),
    },
    TemplateFile {
        rel_path: "prompts/review_tests.md",
        content: include_str!("../../templates/default/prompts/review_tests.md"),
    },
    TemplateFile {
        rel_path: "prompts/scaffold.md",
        content: include_str!("../../templates/default/prompts/scaffold.md"),
    },
    TemplateFile {
        rel_path: "prompts/test_design.md",
        content: include_str!("../../templates/default/prompts/test_design.md"),
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_templates_include_policy_workflow_and_26_prompts() {
        assert_eq!(DEFAULT_TEMPLATES.len(), 29);
        assert!(DEFAULT_TEMPLATES
            .iter()
            .any(|t| t.rel_path == "POLICY.json"));
        assert!(DEFAULT_TEMPLATES
            .iter()
            .any(|t| t.rel_path == "workflow.json"));
        assert!(DEFAULT_TEMPLATES
            .iter()
            .any(|t| t.rel_path == "prompts/design.md"));
    }
}
