//! Advisory filesystem locks with stale-PID detection and jittered backoff.

use crate::error::{ErrorCode, Refused, Result};
use rand::RngExt;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const STALE_LOCK_SECS: u64 = 300;

/// RAII advisory lock file removed automatically on drop.
#[derive(Debug)]
pub struct FileLock {
    path: PathBuf,
}

impl FileLock {
    /// Acquires an exclusive advisory lock at `lock_path` within `timeout_ms`.
    pub fn acquire(lock_path: &Path, timeout_ms: u64) -> Result<Self> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                Refused::new(
                    ErrorCode::Environment,
                    format!("failed creating lock directory {}: {e}", parent.display()),
                )
            })?;
        }

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut attempt: u32 = 0;

        loop {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(lock_path)
            {
                Ok(mut file) => {
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let payload = json!({
                        "pid": std::process::id(),
                        "created_at": now_secs,
                    });
                    let _ = writeln!(file, "{payload}");
                    let _ = file.sync_all();
                    return Ok(Self {
                        path: lock_path.to_path_buf(),
                    });
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    if is_stale_lock(lock_path) {
                        let _ = fs::remove_file(lock_path);
                        continue;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(Refused::new(
                            ErrorCode::Contention,
                            format!("timed out acquiring lock {}", lock_path.display()),
                        )
                        .with_hint(
                            "Retry after the concurrent worker finishes, or remove a dead lock.",
                        ));
                    }
                    attempt = attempt.saturating_add(1);
                    let exp_cap = 20_u64.saturating_mul(1_u64 << attempt.min(6)).min(500);
                    let sleep_ms = rand::rng().random_range(1..=exp_cap);
                    let remaining = deadline.saturating_duration_since(now);
                    std::thread::sleep(Duration::from_millis(sleep_ms).min(remaining));
                }
                Err(err) => {
                    return Err(Refused::new(
                        ErrorCode::Environment,
                        format!("failed creating lock {}: {err}", lock_path.display()),
                    ));
                }
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn is_stale_lock(lock_path: &Path) -> bool {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if let Ok(bytes) = fs::read(lock_path) {
        if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(created) = val.get("created_at").and_then(Value::as_u64) {
                if now_secs.saturating_sub(created) > STALE_LOCK_SECS {
                    return true;
                }
            }
            if let Some(pid) = val.get("pid").and_then(Value::as_u64) {
                if is_pid_dead(pid as u32) {
                    return true;
                }
            }
            return false;
        }
    }

    // Fallback to filesystem mtime if payload could not be parsed.
    fs::metadata(lock_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
        .is_some_and(|age| age.as_secs() > STALE_LOCK_SECS)
}

#[cfg(unix)]
fn is_pid_dead(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    // SAFETY: kill with signal 0 performs existence/permission check without sending a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return false;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn is_pid_dead(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tempfile::TempDir;

    #[test]
    fn concurrent_threads_mutually_exclude() {
        let tmp = TempDir::new().unwrap();
        let lock_path = tmp.path().join("shared.lock");
        let counter = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));

        std::thread::scope(|s| {
            for _ in 0..6 {
                let lp = lock_path.clone();
                let c = Arc::clone(&counter);
                let mc = Arc::clone(&max_concurrent);
                s.spawn(move || {
                    for _ in 0..5 {
                        let _guard = FileLock::acquire(&lp, 5_000).unwrap();
                        let cur = c.fetch_add(1, Ordering::SeqCst) + 1;
                        mc.fetch_max(cur, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(2));
                        c.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
        });

        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
        assert!(!lock_path.exists());
    }

    #[test]
    fn stale_lock_from_dead_pid_is_recovered() {
        let tmp = TempDir::new().unwrap();
        let lock_path = tmp.path().join("stale.lock");
        let payload = json!({
            "pid": 99_999_999_u64,
            "created_at": 1_000_000_u64,
        });
        fs::write(&lock_path, payload.to_string()).unwrap();

        let guard = FileLock::acquire(&lock_path, 500).unwrap();
        assert!(lock_path.exists());
        drop(guard);
        assert!(!lock_path.exists());
    }
}
