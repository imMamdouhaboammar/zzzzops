//! Bounded subprocess execution with hard wall-clock timeouts, process-group cleanup, and stream caps.

use crate::error::{ErrorCode, Refused, Result};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_MAX_STDOUT_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_STDERR_BYTES: usize = 64 * 1024;

/// Environment variables scrubbed from every untrusted child spawned via `run_bounded_*`.
/// Any variable with prefix `INPUT_` or `ACTIONS_` is also scrubbed.
pub const SCRUBBED_ENV: &[&str] = &[
    "NVIDIA_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "ZZZOPS_APP_TOKEN",
    "ZZZOPS_GH_TOKEN_FILE",
    "ACTIONS_RUNTIME_TOKEN",
    "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
    "ACTIONS_ID_TOKEN_REQUEST_URL",
    "ACTIONS_CACHE_URL",
    "ACTIONS_RESULTS_URL",
];

fn is_scrubbed_env(name: &str) -> bool {
    SCRUBBED_ENV.contains(&name)
        || name.starts_with("INPUT_")
        || name.starts_with("ACTIONS_")
        || name.ends_with("_API_KEY")
}

fn is_sandbox_allowlisted_env(name: &str) -> bool {
    name != "ZZZOPS_SANDBOX_USER"
        && !is_scrubbed_env(name)
        && (name.starts_with("ZZZOPS_")
            || name == "NVIDIA_BASE_URL"
            || name.starts_with("NVIDIA_PARALLEL_"))
}

pub(crate) fn sandbox_user() -> Option<String> {
    std::env::var("ZZZOPS_SANDBOX_USER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone)]
pub struct BoundedExecOpts {
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub stdin: Option<Vec<u8>>,
    pub timeout_ms: u64,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for BoundedExecOpts {
    fn default() -> Self {
        Self {
            cwd: PathBuf::from("."),
            env: Vec::new(),
            stdin: None,
            timeout_ms: 60_000,
            max_stdout_bytes: DEFAULT_MAX_STDOUT_BYTES,
            max_stderr_bytes: DEFAULT_MAX_STDERR_BYTES,
            cancel: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BoundedExecResult {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub output_exceeded: bool,
    pub elapsed_ms: u64,
}

/// Runs `program` with `args` under bounded time, memory, and cancellation limits.
pub fn run_bounded_command(
    program: &str,
    args: &[&str],
    opts: &BoundedExecOpts,
) -> Result<BoundedExecResult> {
    let sandbox_user = sandbox_user();

    let mut cmd = if let Some(ref user) = sandbox_user {
        let mut path_val = std::env::var("PATH")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_string());
        let mut home_val = format!("/home/{user}");
        let mut lang_val = "C.UTF-8".to_string();

        let mut allowlisted = BTreeMap::<String, String>::new();
        for (k, v) in std::env::vars() {
            if is_sandbox_allowlisted_env(&k) {
                allowlisted.insert(k, v);
            }
        }
        for (k, v) in &opts.env {
            if k == "PATH" {
                path_val = v.clone();
            } else if k == "HOME" {
                home_val = v.clone();
            } else if k == "LANG" {
                lang_val = v.clone();
            } else if is_sandbox_allowlisted_env(k) {
                allowlisted.insert(k.clone(), v.clone());
            }
        }

        let mut c = Command::new("sudo");
        c.args([
            "-n",
            "-u",
            user.as_str(),
            "env",
            "-i",
            &format!("PATH={path_val}"),
            &format!("HOME={home_val}"),
            &format!("LANG={lang_val}"),
        ]);
        for (k, v) in allowlisted {
            c.arg(format!("{k}={v}"));
        }
        c.arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        for (k, v) in &opts.env {
            if !is_scrubbed_env(k) {
                c.env(k, v);
            }
        }
        c
    };

    for &name in SCRUBBED_ENV {
        cmd.env_remove(name);
    }
    for (k, _) in std::env::vars() {
        if is_scrubbed_env(&k) {
            cmd.env_remove(&k);
        }
    }

    cmd.current_dir(&opts.cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if opts.stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setpgid(0, 0) is async-signal-safe and isolates the child in its own process group.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let start = Instant::now();
    let mut child = cmd.spawn().map_err(|e| {
        Refused::new(
            ErrorCode::OpError,
            format!("failed spawning {program:?}: {e}"),
        )
    })?;

    let stdout_exceeded = Arc::new(AtomicBool::new(false));
    let stderr_exceeded = Arc::new(AtomicBool::new(false));

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let max_out = opts.max_stdout_bytes;
    let max_err = opts.max_stderr_bytes;

    let out_flag = Arc::clone(&stdout_exceeded);
    let out_thread = std::thread::spawn(move || match stdout_pipe {
        Some(r) => read_bounded_stream(r, max_out, &out_flag),
        None => Vec::new(),
    });

    let err_flag = Arc::clone(&stderr_exceeded);
    let err_thread = std::thread::spawn(move || match stderr_pipe {
        Some(r) => read_bounded_stream(r, max_err, &err_flag),
        None => Vec::new(),
    });

    let stdin_thread = if let Some(input) = opts.stdin.clone() {
        child.stdin.take().map(|mut w| {
            std::thread::spawn(move || {
                let _ = w.write_all(&input);
                let _ = w.flush();
            })
        })
    } else {
        None
    };

    let deadline = start + Duration::from_millis(opts.timeout_ms.max(1));
    let mut timed_out = false;
    let mut cancelled = false;
    let mut exit_code: Option<i32> = None;
    let mut sleep_ms = 2_u64;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                if opts
                    .cancel
                    .as_ref()
                    .is_some_and(|c| c.load(Ordering::Relaxed))
                {
                    cancelled = true;
                    terminate_process_tree(&mut child);
                    break;
                }
                if Instant::now() >= deadline {
                    timed_out = true;
                    terminate_process_tree(&mut child);
                    break;
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(sleep_ms).min(rem));
                sleep_ms = (sleep_ms * 2).min(25);
            }
            Err(e) => {
                terminate_process_tree(&mut child);
                return Err(Refused::new(
                    ErrorCode::OpError,
                    format!("error polling {program:?}: {e}"),
                ));
            }
        }
    }

    if let Some(t) = stdin_thread {
        let _ = t.join();
    }
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();

    Ok(BoundedExecResult {
        exit_code,
        stdout,
        stderr,
        timed_out,
        cancelled,
        output_exceeded: stdout_exceeded.load(Ordering::Relaxed)
            || stderr_exceeded.load(Ordering::Relaxed),
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

/// Runs a shell command (`sh -lc` on Unix, `sh -c` when `ZZZOPS_SANDBOX_USER` is set, `cmd /C` on Windows) with bounded execution limits.
pub fn run_bounded_shell(command: &str, opts: &BoundedExecOpts) -> Result<BoundedExecResult> {
    #[cfg(windows)]
    {
        run_bounded_command("cmd", &["/C", command], opts)
    }
    #[cfg(not(windows))]
    {
        let flag = if sandbox_user().is_some() {
            "-c"
        } else {
            "-lc"
        };
        run_bounded_command("sh", &[flag, command], opts)
    }
}

fn read_bounded_stream<R: Read>(mut reader: R, limit: usize, exceeded: &AtomicBool) -> Vec<u8> {
    let mut buf = Vec::with_capacity(limit.min(8192));
    let mut chunk = [0_u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < limit {
                    let take = (limit - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        exceeded.store(true, Ordering::Relaxed);
                    }
                } else {
                    exceeded.store(true, Ordering::Relaxed);
                }
            }
            Err(_) => break,
        }
    }
    buf
}

#[cfg(unix)]
fn terminate_process_tree(child: &mut Child) {
    let pgid = child.id() as libc::pid_t;
    if pgid > 0 {
        // SAFETY: child called setpgid(0, 0) in pre_exec, so pgid equals its process group ID.
        unsafe {
            libc::killpg(pgid, libc::SIGTERM);
        }
        let grace_end = Instant::now() + Duration::from_millis(250);
        while Instant::now() < grace_end {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    } else {
        let _ = child.kill();
    }
    let _ = child.wait();
}

#[cfg(not(unix))]
fn terminate_process_tree(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn timeout_kills_subprocess_group_quickly() {
        let tmp = TempDir::new().unwrap();
        let opts = BoundedExecOpts {
            cwd: tmp.path().to_path_buf(),
            timeout_ms: 250,
            ..Default::default()
        };
        let res = run_bounded_shell("sleep 30", &opts).unwrap();
        assert!(res.timed_out);
        assert!(!res.cancelled);
        assert!(res.elapsed_ms < 2000, "took {}ms", res.elapsed_ms);
    }

    #[test]
    fn stdout_cap_truncates_and_marks_output_exceeded() {
        let tmp = TempDir::new().unwrap();
        let opts = BoundedExecOpts {
            cwd: tmp.path().to_path_buf(),
            timeout_ms: 5_000,
            max_stdout_bytes: 128,
            ..Default::default()
        };
        let res = run_bounded_shell("head -c 2048 /dev/zero | tr '\\0' 'a'", &opts).unwrap();
        assert!(!res.timed_out);
        assert!(res.output_exceeded);
        assert_eq!(res.stdout.len(), 128);
    }
}
