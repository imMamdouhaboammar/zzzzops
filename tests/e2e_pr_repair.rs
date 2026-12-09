use assert_cmd::Command;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = StdCommand::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn setup_remote_and_clone() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("remote.git");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(
        tmp.path(),
        &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["config", "user.name", "Test Agent"]);
    git(&work, &["config", "user.email", "agent@example.com"]);
    git(&work, &["checkout", "-b", "main"]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::write(work.join("src/a.txt"), "base\n").unwrap();
    git(&work, &["add", "src/a.txt"]);
    git(&work, &["commit", "-m", "init"]);
    git(&work, &["push", "-u", "origin", "main"]);
    (tmp, bare, work)
}

fn run_cli(work: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(work)
        .env("ZZZOPS_NOW", "1760000100")
        .args(args)
        .output()
        .unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "cli {:?} (rc={rc}) did not emit json ({e}):\nstdout: {}\nstderr: {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (rc, val)
}

#[test]
fn pr_base_checks_out_pr_head_and_merges_base() {
    let (_tmp, _bare, work) = setup_remote_and_clone();

    // Create a PR branch with a non-conflicting change and push to refs/pull/42/head.
    git(&work, &["checkout", "-b", "pr-42"]);
    std::fs::write(work.join("src/feature.txt"), "feature\n").unwrap();
    git(&work, &["add", "src/feature.txt"]);
    git(&work, &["commit", "-m", "feat: add feature"]);
    let pr_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/42/head"]);

    // Advance main with another non-conflicting file, and bootstrap .zzzops.
    git(&work, &["checkout", "main"]);
    std::fs::write(work.join("src/main_only.txt"), "main\n").unwrap();
    git(&work, &["add", "src/main_only.txt"]);
    git(&work, &["commit", "-m", "chore: advance main"]);
    let (rc_boot, boot) = run_cli(&work, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
    git(&work, &["push", "origin", "main"]);
    let base_tip = git(&work, &["rev-parse", "HEAD"]);

    let goal_path = work.join("goal.json");
    std::fs::write(
        &goal_path,
        serde_json::to_string_pretty(&json!({
            "title": "Repair PR #42",
            "spec": "Merge main and keep feature intact",
            "graph": "pr_repair",
            "links": {
                "pr": {
                    "number": 42,
                    "head_sha": pr_head,
                    "head_repo": "contrib/repo",
                    "head_ref": "pr-42",
                    "base_ref": "main",
                    "is_fork": true
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc_new, new_out) = run_cli(&work, &["new", "--file", "goal.json"]);
    assert_eq!(rc_new, 0, "new failed: {new_out}");
    let gid = new_out["goal"].as_u64().unwrap();

    let (rc_start, start_out) = run_cli(
        &work,
        &[
            "start",
            "--as",
            "agent:test",
            &gid.to_string(),
            "pr_base",
        ],
    );
    assert_eq!(rc_start, 0, "start pr_base failed: {start_out}");
    assert_eq!(start_out["op_ok"], true);
    assert_eq!(start_out["output"]["branch"], "main");
    assert_eq!(start_out["output"]["base_commit"], base_tip);
    assert_eq!(start_out["output"]["pr_head"], pr_head);
    assert_eq!(start_out["output"]["merged_base"], true);
    assert_eq!(start_out["output"]["conflicts"], json!([]));

    let wt = work.join(".zzzops/worktrees").join(format!("g{gid}"));
    let parents_line = git(&wt, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parents: Vec<&str> = parents_line.split_whitespace().collect();
    assert_eq!(parents.len(), 3, "expected merge commit with 2 parents, got: {parents_line}");
    assert_eq!(parents[1], pr_head);
    assert_eq!(parents[2], base_tip);
}

#[test]
fn pr_base_conflict_returns_findings_not_refusal() {
    let (_tmp, _bare, work) = setup_remote_and_clone();

    // PR branch modifies src/a.txt.
    git(&work, &["checkout", "-b", "pr-43"]);
    std::fs::write(work.join("src/a.txt"), "pr-change\n").unwrap();
    git(&work, &["add", "src/a.txt"]);
    git(&work, &["commit", "-m", "feat: pr change"]);
    let pr_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/43/head"]);

    // Main also modifies src/a.txt -> merge conflict.
    git(&work, &["checkout", "main"]);
    std::fs::write(work.join("src/a.txt"), "main-change\n").unwrap();
    git(&work, &["add", "src/a.txt"]);
    git(&work, &["commit", "-m", "chore: main change"]);
    let (rc_boot, boot) = run_cli(&work, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
    git(&work, &["push", "origin", "main"]);

    let goal_path = work.join("goal.json");
    std::fs::write(
        &goal_path,
        serde_json::to_string_pretty(&json!({
            "title": "Repair PR #43",
            "spec": "Resolve conflict in src/a.txt",
            "graph": "pr_repair",
            "links": {
                "pr": {
                    "number": 43,
                    "head_sha": pr_head,
                    "head_repo": "contrib/repo",
                    "head_ref": "pr-43",
                    "base_ref": "main",
                    "is_fork": true
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc_new, new_out) = run_cli(&work, &["new", "--file", "goal.json"]);
    assert_eq!(rc_new, 0, "new failed: {new_out}");
    let gid = new_out["goal"].as_u64().unwrap();

    let (rc_start, start_out) = run_cli(
        &work,
        &[
            "start",
            "--as",
            "agent:test",
            &gid.to_string(),
            "pr_base",
        ],
    );
    assert_eq!(rc_start, 0, "start pr_base failed: {start_out}");
    assert_eq!(start_out["op_ok"], true);
    assert_eq!(start_out["output"]["merged_base"], false);
    assert_eq!(start_out["output"]["conflicts"], json!(["src/a.txt"]));

    // Worktree must be left clean at pr_head.
    let wt = work.join(".zzzops/worktrees").join(format!("g{gid}"));
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), pr_head);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");

    // Verify findings with target == "implement" were recorded on pr_base.
    let (rc_show, show_out) = run_cli(&work, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    let findings = show_out["document"]["records"]["pr_base"]["findings"]
        .as_array()
        .expect("pr_base findings array");
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["target"], "implement");
    assert_eq!(findings[0]["status"], "open");
}

#[test]
fn pr_repair_graph_validates() {
    let (_tmp, _bare, work) = setup_remote_and_clone();
    let (rc_boot, boot) = run_cli(&work, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
    git(&work, &["push", "origin", "main"]);

    let (rc_val, val_out) = run_cli(&work, &["validate", "--policy", "--dir", ".zzzops"]);
    assert_eq!(rc_val, 0, "validate failed: {val_out}");
    assert_eq!(val_out["ok"], true);

    let wf: Value = serde_json::from_str(
        &std::fs::read_to_string(work.join(".zzzops/workflow.json")).unwrap(),
    )
    .unwrap();
    assert!(
        wf["graphs"]["pr_repair"].is_object(),
        "expected pr_repair graph in bootstrapped workflow.json"
    );
}
