//! Git-native storage, CAS commits, leases, worktrees, and `gh` wrapper.

pub mod batch;
pub mod ci_gate;
pub mod gh;
pub mod leases;
pub mod runner;
pub mod store;
pub mod worktree;

use crate::error::{ErrorCode, Refused, Result};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;

/// Atomically writes `bytes` to `target` using a same-directory temp file and rename.
pub fn atomic_write(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = target.parent().ok_or_else(|| {
        Refused::new(
            ErrorCode::Environment,
            format!("invalid path: {}", target.display()),
        )
    })?;
    std::fs::create_dir_all(parent).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed creating directory {}: {e}", parent.display()),
        )
    })?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed creating temp file in {}: {e}", parent.display()),
        )
    })?;
    tmp.write_all(bytes)
        .and_then(|_| tmp.flush())
        .map_err(|e| {
            Refused::new(
                ErrorCode::Environment,
                format!("failed writing temp file for {}: {e}", target.display()),
            )
        })?;
    let file: File = tmp.as_file().try_clone().map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed cloning temp handle: {e}"),
        )
    })?;
    let _ = file.sync_all();
    tmp.persist(target).map_err(|e| {
        Refused::new(
            ErrorCode::Environment,
            format!("failed persisting {}: {}", target.display(), e.error),
        )
    })?;
    Ok(())
}
