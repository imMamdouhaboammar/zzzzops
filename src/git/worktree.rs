//! Per-goal worktree lifecycle, review-free `code_tree`, `change` identity, and preserved test scope.

use crate::canon::hash_bytes;
use crate::error::{EngineError, ErrorCode, Refused, Result};
use crate::git::runner::Git;
use crate::git::store::work_ref;
use crate::schema::REVIEW_PATH;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Returns the isolated local worktree path `.zzzops/worktrees/g<id>`.
pub fn worktree_path(git: &Git, goal_id: u64) -> PathBuf {
    git.repo_root
        .join(".zzzops")
        .join("worktrees")
        .join(format!("g{goal_id}"))
}

/// Ensures `.zzzops/worktrees/g<id>` exists on `<ns>/work/g<id>` branched from `base_commit`.
pub fn ensure_worktree(git: &Git, goal_id: u64, base_commit: &str) -> Result<PathBuf> {
    let wt = worktree_path(git, goal_id);
    let wref = work_ref(&git.namespace, goal_id);
    if wt.exists() {
        #[cfg(unix)]
        if crate::exec::sandbox_user().is_some() {
            ensure_sandbox_worktree_permissions(&wt)?;
        }
        return Ok(wt);
    }
    if let Some(parent) = wt.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            Refused::new(
                ErrorCode::Environment,
                format!("failed creating worktrees dir: {e}"),
            )
        })?;
    }
    if git.rev_parse_opt(&wref)?.is_none() {
        git.update_ref_cas(&wref, base_commit, None)?;
    }
    let short_branch = wref.trim_start_matches("refs/heads/");
    let wt_str = wt.to_string_lossy();
    let out = git.run(&["worktree", "add", &wt_str, short_branch])?;
    if out.rc != 0 {
        return Err(EngineError(format!("git worktree add failed: {}", out.stderr)).into());
    }
    #[cfg(unix)]
    if crate::exec::sandbox_user().is_some() {
        ensure_sandbox_worktree_permissions(&wt)?;
    }
    Ok(wt)
}

#[cfg(unix)]
fn ensure_sandbox_worktree_permissions(root: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // SAFETY: geteuid has no preconditions and always returns the current effective UID.
    let euid = unsafe { libc::geteuid() };
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let meta = std::fs::symlink_metadata(&dir).map_err(|e| {
            Refused::new(
                ErrorCode::Environment,
                format!("failed reading metadata for {}: {e}", dir.display()),
            )
        })?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let mode = meta.permissions().mode();
            let desired = mode | 0o777;
            if meta.uid() == euid && desired != mode {
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(desired)).map_err(
                    |e| {
                        Refused::new(
                            ErrorCode::Environment,
                            format!("failed setting permissions on {}: {e}", dir.display()),
                        )
                    },
                )?;
            }
            let entries = std::fs::read_dir(&dir).map_err(|e| {
                Refused::new(
                    ErrorCode::Environment,
                    format!("failed reading dir {}: {e}", dir.display()),
                )
            })?;
            for entry in entries {
                let entry = entry.map_err(|e| {
                    Refused::new(
                        ErrorCode::Environment,
                        format!("failed iterating dir {}: {e}", dir.display()),
                    )
                })?;
                if entry.file_name() == ".git" {
                    continue;
                }
                let path = entry.path();
                let emeta = std::fs::symlink_metadata(&path).map_err(|e| {
                    Refused::new(
                        ErrorCode::Environment,
                        format!("failed reading metadata for {}: {e}", path.display()),
                    )
                })?;
                if emeta.file_type().is_symlink() {
                    continue;
                }
                if emeta.is_dir() {
                    stack.push(path);
                } else {
                    let emode = emeta.permissions().mode();
                    let exec = if (emode & 0o111) != 0 { 0o111 } else { 0 };
                    let desired = emode | 0o666 | exec;
                    if emeta.uid() == euid && desired != emode {
                        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(desired))
                            .map_err(|e| {
                            Refused::new(
                                ErrorCode::Environment,
                                format!("failed setting permissions on {}: {e}", path.display()),
                            )
                        })?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Refuses worktree mutations if uncommitted files exist inside `wt`.
pub fn require_clean_worktree(git: &Git, wt: &Path) -> Result<()> {
    let out = git.run_in(wt, &["status", "--porcelain"], None, &[])?;
    if out.rc != 0 {
        return Err(EngineError(format!("git status failed: {}", out.stderr)).into());
    }
    if !out.stdout.is_empty() {
        return Err(Refused::new(
            ErrorCode::DirtyWorktree,
            format!("worktree {} has uncommitted changes", wt.display()),
        ));
    }
    Ok(())
}

/// Computes the tree hash for `commit_oid` with `.zzzops/reviews` removed (`code_tree`).
pub fn code_tree_without_reviews(git: &Git, commit_oid: &str) -> Result<String> {
    let tmp_idx = tempfile::NamedTempFile::new()
        .map_err(|e| EngineError(format!("failed creating temporary git index: {e}")))?;
    let idx_path = tmp_idx.path().to_string_lossy().to_string();
    let _ = std::fs::remove_file(tmp_idx.path());
    let env = [("GIT_INDEX_FILE", idx_path.as_str())];
    let read_out = git.run_in(&git.repo_root, &["read-tree", commit_oid], None, &env)?;
    if read_out.rc != 0 {
        return Err(EngineError(format!("git read-tree failed: {}", read_out.stderr)).into());
    }
    let _ = git.run_in(
        &git.repo_root,
        &[
            "rm",
            "-r",
            "--cached",
            "--ignore-unmatch",
            "--quiet",
            REVIEW_PATH,
        ],
        None,
        &env,
    );
    let wt_out = git.run_in(&git.repo_root, &["write-tree"], None, &env)?;
    let _ = std::fs::remove_file(&idx_path);
    if wt_out.rc != 0 {
        return Err(EngineError(format!("git write-tree failed: {}", wt_out.stderr)).into());
    }
    Ok(wt_out.stdout_str())
}

/// Computes canonical `change` identity from the diff between `base` tree and `code_tree`.
pub fn compute_change_id(git: &Git, base_oid: &str, code_tree: &str) -> Result<String> {
    let out = git.run(&[
        "diff-tree",
        "--no-renames",
        "--full-index",
        "-p",
        base_oid,
        code_tree,
    ])?;
    if out.rc != 0 {
        return Err(EngineError(format!("git diff-tree failed: {}", out.stderr)).into());
    }
    Ok(hash_bytes(&out.stdout))
}

/// Lists paths modified between `base_oid` and `head_oid`, excluding `.zzzops/reviews/`.
pub fn changed_code_paths(git: &Git, base_oid: &str, head_oid: &str) -> Result<BTreeSet<String>> {
    let out = git.run(&["diff", "--name-only", base_oid, head_oid])?;
    if out.rc != 0 {
        return Err(EngineError(format!("git diff --name-only failed: {}", out.stderr)).into());
    }
    let prefix = format!("{REVIEW_PATH}/");
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|p| !p.is_empty() && p != REVIEW_PATH && !p.starts_with(&prefix))
        .collect())
}

/// Verifies previously frozen test paths stay disjoint from non-test implementation paths (PR #790).
pub fn verify_preserved_test_scope(
    prior_frozen: &BTreeSet<String>,
    candidate_paths: &BTreeSet<String>,
    excluded_paths: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    for path in prior_frozen {
        if excluded_paths.contains(path) {
            return Err(Refused::new(
                ErrorCode::TestFreeze,
                format!("preserved test path {path:?} cannot be excluded by implementation"),
            ));
        }
    }
    let mut owned = prior_frozen.clone();
    for path in candidate_paths {
        if !excluded_paths.contains(path) {
            owned.insert(path.clone());
        }
    }
    Ok(owned)
}
