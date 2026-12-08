//! First-class `zzzzops bootstrap` command writing and validating `.zzzops/`.

use crate::cli::{discover_git, GlobalOpts};
use crate::error::{ErrorCode, Refused, Result};
use crate::git::atomic_write;
use crate::ops::KNOWN_OPS;
use crate::schema::policy::validate_policy;
use crate::schema::workflow::validate_workflow;
use crate::templates::DEFAULT_TEMPLATES;
use clap::Args;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Debug, Clone, Args)]
pub struct BootstrapArgs {
    #[arg(
        long,
        help = "Target repository root (defaults to discovered git root)"
    )]
    pub dir: Option<PathBuf>,
    #[arg(long, help = "Preview files without writing to disk")]
    pub dry_run: bool,
    #[arg(long, help = "Overwrite existing .zzzops files")]
    pub force: bool,
    #[arg(long, help = "Stage and commit .zzzops/ on the current branch")]
    pub commit: bool,
}

pub fn run(g: &GlobalOpts, args: BootstrapArgs) -> Result<Value> {
    let root = match args.dir {
        Some(d) => d,
        None => match discover_git(g) {
            Ok(git) => git.repo_root,
            Err(_) => std::env::current_dir().map_err(|e| {
                Refused::new(ErrorCode::Environment, format!("failed reading cwd: {e}"))
            })?,
        },
    };
    let zdir = root.join(".zzzops");
    let int_branch = g.integration.as_deref().unwrap_or("main");

    let mut written = Vec::new();
    let mut skipped = Vec::new();
    let mut policy_val: Option<Value> = None;
    let mut workflow_val: Option<Value> = None;

    for tpl in DEFAULT_TEMPLATES {
        let dest = zdir.join(tpl.rel_path);
        let content_str = if tpl.rel_path == "POLICY.json" {
            let mut pol: Value = serde_json::from_str(tpl.content).map_err(|e| {
                Refused::new(
                    ErrorCode::EngineBug,
                    format!("embedded POLICY.json invalid: {e}"),
                )
            })?;
            pol["settings"]["integration_branch"] = Value::String(int_branch.to_string());
            policy_val = Some(pol.clone());
            let mut out = serde_json::to_string_pretty(&pol).expect("pretty JSON infallible");
            out.push('\n');
            out
        } else {
            if tpl.rel_path == "workflow.json" {
                workflow_val = serde_json::from_str(tpl.content).ok();
            }
            tpl.content.to_string()
        };

        if dest.exists() && !args.force {
            skipped.push(format!(".zzzops/{}", tpl.rel_path));
            continue;
        }
        if !args.dry_run {
            atomic_write(&dest, content_str.as_bytes())?;
        }
        written.push(format!(".zzzops/{}", tpl.rel_path));
    }

    // Validate generated policy & workflow immediately.
    if let Some(pol) = &policy_val {
        let errs = validate_policy(pol);
        if !errs.is_empty() {
            return Err(Refused::new(ErrorCode::PolicyInvalid, errs.join("; ")));
        }
    }
    if let Some(wf) = &workflow_val {
        let errs = validate_workflow(
            wf,
            policy_val.as_ref(),
            |p| {
                DEFAULT_TEMPLATES
                    .iter()
                    .any(|t| t.rel_path == format!("prompts/{p}"))
            },
            KNOWN_OPS,
        );
        if !errs.is_empty() {
            return Err(Refused::new(ErrorCode::PolicyInvalid, errs.join("; ")));
        }
    }

    let mut committed = false;
    if args.commit && !args.dry_run && !written.is_empty() {
        let git = crate::git::runner::Git::discover(&root, &g.namespace)?;
        let add_out = git.run(&["add", ".zzzops"])?;
        if add_out.rc != 0 {
            return Err(Refused::new(
                ErrorCode::Environment,
                format!("git add .zzzops failed: {}", add_out.stderr),
            ));
        }
        let status = git.run(&["diff", "--cached", "--quiet", "--", ".zzzops"])?;
        if status.rc != 0 {
            let c_out = git.run(&[
                "commit",
                "-m",
                "chore(zzzops): bootstrap workflow policy and prompts",
            ])?;
            if c_out.rc != 0 {
                return Err(Refused::new(
                    ErrorCode::Environment,
                    format!("git commit failed: {}", c_out.stderr),
                ));
            }
            committed = true;
        }
    }

    Ok(json!({
        "ok": true,
        "root": root,
        "integration_branch": int_branch,
        "dry_run": args.dry_run,
        "written": written,
        "skipped": skipped,
        "committed": committed,
    }))
}
