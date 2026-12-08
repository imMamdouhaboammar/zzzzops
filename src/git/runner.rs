//! Safe Git subprocess execution, object helpers, and `ZZZOPS_TRACE` network logging.

use crate::canon::{git_date, read_now};
use crate::error::{EngineError, ErrorCode, Refused, Result};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Subprocess execution wrapper bound to a repository root and ref namespace.
#[derive(Debug, Clone)]
pub struct Git {
    pub repo_root: PathBuf,
    pub git_dir: PathBuf,
    pub namespace: String,
}

#[derive(Debug, Clone)]
pub struct CmdOut {
    pub rc: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl CmdOut {
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim().to_string()
    }
}

impl Git {
    /// Discovers repository root and common git dir from `start_dir`.
    pub fn discover(start_dir: &Path, namespace: &str) -> Result<Self> {
        let out = run_raw(
            start_dir,
            &["rev-parse", "--show-toplevel", "--git-common-dir"],
            None,
            &[],
        )?;
        if out.rc != 0 {
            return Err(Refused::new(
                ErrorCode::NotBootstrapped,
                format!("not inside a git repository: {}", start_dir.display()),
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.lines();
        let top = lines.next().unwrap_or("").trim();
        let common = lines.next().unwrap_or("").trim();
        if top.is_empty() || common.is_empty() {
            return Err(Refused::new(
                ErrorCode::Environment,
                "git rev-parse returned empty paths",
            ));
        }
        let repo_root = PathBuf::from(top);
        let common_path = Path::new(common);
        let git_dir = if common_path.is_absolute() {
            common_path.to_path_buf()
        } else {
            start_dir.join(common_path)
        };
        Ok(Self {
            repo_root,
            git_dir,
            namespace: namespace.to_string(),
        })
    }

    pub fn run(&self, args: &[&str]) -> Result<CmdOut> {
        self.run_in(&self.repo_root, args, None, &[])
    }

    pub fn run_in(
        &self,
        dir: &Path,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
        extra_env: &[(&str, &str)],
    ) -> Result<CmdOut> {
        let is_net = matches!(args.first().copied(), Some("fetch" | "push" | "ls-remote"));
        let start = Instant::now();
        let out = run_raw(dir, args, stdin_bytes, extra_env)?;
        if is_net {
            trace_network("git", args, out.rc, start.elapsed().as_millis() as u64);
        }
        Ok(out)
    }

    pub fn ok(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args)?;
        if out.rc != 0 {
            return Err(
                EngineError(format!("git {} failed: {}", args.join(" "), out.stderr)).into(),
            );
        }
        Ok(out.stdout_str())
    }

    pub fn rev_parse_opt(&self, rev: &str) -> Result<Option<String>> {
        let out = self.run(&["rev-parse", "--verify", "--quiet", rev])?;
        if out.rc == 0 {
            let s = out.stdout_str();
            if !s.is_empty() {
                return Ok(Some(s));
            }
        }
        Ok(None)
    }

    pub fn hash_blob(&self, data: &[u8]) -> Result<String> {
        let out = self.run_in(
            &self.repo_root,
            &["hash-object", "-w", "--stdin"],
            Some(data),
            &[],
        )?;
        if out.rc != 0 {
            return Err(EngineError(format!("git hash-object failed: {}", out.stderr)).into());
        }
        Ok(out.stdout_str())
    }

    pub fn cat_blob(&self, spec: &str) -> Result<Option<Vec<u8>>> {
        let out = self.run(&["cat-file", "blob", spec])?;
        if out.rc != 0 {
            return Ok(None);
        }
        Ok(Some(out.stdout))
    }

    pub fn cat_commit(&self, oid: &str) -> Result<Vec<u8>> {
        let out = self.run(&["cat-file", "commit", oid])?;
        if out.rc != 0 {
            return Err(
                EngineError(format!("git cat-file commit {oid} failed: {}", out.stderr)).into(),
            );
        }
        Ok(out.stdout)
    }

    pub fn mktree_single(&self, filename: &str, blob_oid: &str) -> Result<String> {
        let entry = format!("100644 blob {blob_oid}\t{filename}\n");
        let out = self.run_in(&self.repo_root, &["mktree"], Some(entry.as_bytes()), &[])?;
        if out.rc != 0 {
            return Err(EngineError(format!("git mktree failed: {}", out.stderr)).into());
        }
        Ok(out.stdout_str())
    }

    pub fn commit_tree(
        &self,
        tree_oid: &str,
        parent: Option<&str>,
        message: &str,
    ) -> Result<String> {
        let mut args = vec!["commit-tree", tree_oid];
        if let Some(p) = parent {
            args.push("-p");
            args.push(p);
        }
        let now = read_now()?;
        let date_str = git_date(now);
        let env_pairs = [
            ("GIT_AUTHOR_DATE", date_str.as_str()),
            ("GIT_COMMITTER_DATE", date_str.as_str()),
        ];
        let out = self.run_in(&self.repo_root, &args, Some(message.as_bytes()), &env_pairs)?;
        if out.rc != 0 {
            return Err(EngineError(format!("git commit-tree failed: {}", out.stderr)).into());
        }
        Ok(out.stdout_str())
    }

    pub fn has_remote(&self, remote: &str) -> Result<bool> {
        let out = self.run(&["remote", "get-url", remote])?;
        Ok(out.rc == 0)
    }

    pub fn ls_remote(&self, remote: &str, pattern: &str) -> Result<BTreeMap<String, String>> {
        let out = self.run(&["ls-remote", "--refs", remote, pattern])?;
        if out.rc != 0 {
            return Err(Refused::new(
                ErrorCode::Remote,
                format!("git ls-remote {remote} failed: {}", out.stderr),
            ));
        }
        let mut map = BTreeMap::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((oid, rname)) = line.split_once('\t') {
                map.insert(rname.trim().to_string(), oid.trim().to_string());
            }
        }
        Ok(map)
    }

    pub fn update_ref_cas(
        &self,
        refname: &str,
        new_oid: &str,
        old_oid: Option<&str>,
    ) -> Result<()> {
        let out = match old_oid {
            Some(old) => self.run(&["update-ref", refname, new_oid, old]),
            None => self.run(&["update-ref", refname, new_oid, crate::canon::ZERO_OID]),
        }?;
        if out.rc != 0 {
            return Err(Refused::new(
                ErrorCode::ClaimLost,
                format!("CAS update failed for {refname}: {}", out.stderr),
            ));
        }
        Ok(())
    }

    pub fn push_cas(&self, remote: &str, updates: &[(&str, &str, &str)]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut args: Vec<String> = vec!["push".into(), "--atomic".into()];
        for (refname, _new_oid, old_oid) in updates {
            args.push(format!("--force-with-lease={refname}:{old_oid}"));
        }
        args.push(remote.into());
        for (refname, new_oid, _old_oid) in updates {
            if new_oid == &crate::canon::ZERO_OID {
                args.push(format!(":{refname}"));
            } else {
                args.push(format!("{new_oid}:{refname}"));
            }
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.run(&arg_refs)?;
        if out.rc != 0 {
            let lower = out.stderr.to_ascii_lowercase();
            if lower.contains("stale info")
                || lower.contains("rejected")
                || lower.contains("failed to lock")
            {
                return Err(Refused::new(
                    ErrorCode::ClaimLost,
                    format!("atomic push lost race: {}", out.stderr.trim()),
                ));
            }
            if lower.contains("protected branch") || lower.contains("pre-receive hook declined") {
                return Err(Refused::new(
                    ErrorCode::PushRefused,
                    format!("push refused by remote rule: {}", out.stderr.trim()),
                ));
            }
            return Err(Refused::new(
                ErrorCode::Remote,
                format!("git push failed: {}", out.stderr.trim()),
            ));
        }
        Ok(())
    }
}

fn run_raw(
    dir: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    extra_env: &[(&str, &str)],
) -> Result<CmdOut> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Refused::new(ErrorCode::Environment, format!("failed spawning git: {e}")))?;
    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(bytes)
                .map_err(|e| EngineError(format!("failed writing git stdin: {e}")))?;
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| EngineError(format!("failed waiting on git: {e}")))?;
    Ok(CmdOut {
        rc: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

pub fn trace_network(bin: &str, args: &[&str], rc: i32, ms: u64) {
    let Ok(path) = std::env::var("ZZZOPS_TRACE") else {
        return;
    };
    if path.trim().is_empty() {
        return;
    }
    let mut cmd_vec = Vec::with_capacity(args.len() + 1);
    cmd_vec.push(bin);
    cmd_vec.extend_from_slice(args);
    let line = json!({
        "cmd": cmd_vec,
        "rc": rc,
        "ms": ms,
    });
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(fh, "{line}");
    }
}
