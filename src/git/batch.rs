//! Single-process batched Git object reader via `git cat-file --batch`.

use crate::error::{EngineError, ErrorCode, Refused, Result};
use crate::git::runner::Git;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct BatchObject {
    pub oid: String,
    pub kind: String,
    pub data: Vec<u8>,
}

/// Reads arbitrary Git objects (`<oid>`, `<rev>:<path>`, etc.) in a single `git cat-file --batch` call.
pub fn cat_file_batch(git: &Git, specs: &[String]) -> Result<Vec<Option<BatchObject>>> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }

    let mut child = Command::new("git")
        .current_dir(&git.repo_root)
        .args(["cat-file", "--batch"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            Refused::new(
                ErrorCode::Environment,
                format!("failed spawning git cat-file --batch: {e}"),
            )
        })?;

    let stdin = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| EngineError("git cat-file --batch missing stdout".into()))?;
    let stderr = child.stderr.take();

    let owned_specs: Vec<String> = specs.to_vec();
    let writer_handle = std::thread::spawn(move || -> std::io::Result<()> {
        if let Some(mut w) = stdin {
            for spec in &owned_specs {
                w.write_all(spec.as_bytes())?;
                w.write_all(b"\n")?;
            }
            w.flush()?;
        }
        Ok(())
    });

    let stderr_handle = std::thread::spawn(move || -> String {
        let mut buf = String::new();
        if let Some(mut r) = stderr {
            let _ = r.read_to_string(&mut buf);
        }
        buf
    });

    let mut reader = BufReader::new(stdout);
    let mut results = Vec::with_capacity(specs.len());
    let mut header = String::new();

    for spec in specs {
        header.clear();
        let n = reader
            .read_line(&mut header)
            .map_err(|e| EngineError(format!("failed reading cat-file header for {spec}: {e}")))?;
        if n == 0 {
            return Err(EngineError(format!(
                "unexpected EOF from git cat-file --batch at {spec}"
            ))
            .into());
        }
        let line = header.trim_end_matches(['\r', '\n']);
        if line.ends_with(" missing") || line == "missing" {
            results.push(None);
            continue;
        }
        let mut parts = line.split_whitespace();
        let oid = parts
            .next()
            .ok_or_else(|| EngineError(format!("malformed cat-file header: {line:?}")))?
            .to_string();
        let kind = parts
            .next()
            .ok_or_else(|| EngineError(format!("malformed cat-file header: {line:?}")))?
            .to_string();
        let size: usize = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(|| EngineError(format!("malformed cat-file size: {line:?}")))?;

        let mut data = vec![0_u8; size];
        reader
            .read_exact(&mut data)
            .map_err(|e| EngineError(format!("failed reading cat-file body for {spec}: {e}")))?;

        let mut lf = [0_u8; 1];
        reader.read_exact(&mut lf).map_err(|e| {
            EngineError(format!(
                "failed reading cat-file trailing newline for {spec}: {e}"
            ))
        })?;

        results.push(Some(BatchObject { oid, kind, data }));
    }

    let writer_res = writer_handle
        .join()
        .map_err(|_| EngineError("cat-file writer thread panicked".into()))?;
    if let Err(e) = writer_res {
        return Err(EngineError(format!("cat-file stdin write failed: {e}")).into());
    }
    let err_text = stderr_handle.join().unwrap_or_default();
    let status = child
        .wait()
        .map_err(|e| EngineError(format!("failed waiting on git cat-file --batch: {e}")))?;
    if !status.success() {
        return Err(
            EngineError(format!("git cat-file --batch failed: {}", err_text.trim())).into(),
        );
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command as StdCommand;
    use tempfile::TempDir;

    fn git_cmd(dir: &Path, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn reads_blob_commit_and_missing_in_single_batch() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git_cmd(dir, &["init", "-b", "main"]);
        git_cmd(dir, &["config", "user.name", "Batch Bot"]);
        git_cmd(dir, &["config", "user.email", "batch@example.com"]);
        std::fs::write(dir.join("hello.txt"), "hello batch\n").unwrap();
        git_cmd(dir, &["add", "hello.txt"]);
        git_cmd(dir, &["commit", "-m", "init"]);
        let head = git_cmd(dir, &["rev-parse", "HEAD"]);

        let git = Git::discover(dir, "zzzops").unwrap();
        let specs = vec![
            format!("{head}:hello.txt"),
            head.clone(),
            format!("{head}:does_not_exist.txt"),
        ];
        let objs = cat_file_batch(&git, &specs).unwrap();
        assert_eq!(objs.len(), 3);
        let blob = objs[0].as_ref().unwrap();
        assert_eq!(blob.kind, "blob");
        assert_eq!(blob.data, b"hello batch\n");
        let commit = objs[1].as_ref().unwrap();
        assert_eq!(commit.kind, "commit");
        assert!(String::from_utf8_lossy(&commit.data).contains("init"));
        assert!(objs[2].is_none());
    }
}
