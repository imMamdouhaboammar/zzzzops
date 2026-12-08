use assert_cmd::Command;
use serde_json::Value;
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
    std::fs::write(work.join("README.md"), "# test\n").unwrap();
    git(&work, &["add", "README.md"]);
    git(&work, &["commit", "-m", "init"]);
    git(&work, &["push", "-u", "origin", "main"]);
    (tmp, bare, work)
}

fn run_cli(work: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(work)
        .args(args)
        .output()
        .unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).expect("cli emits json");
    (rc, val)
}

#[test]
fn bootstrap_validate_idempotency_and_policy_branch_pause() {
    let (_tmp, _bare, work) = setup_remote_and_clone();

    let (rc, boot) = run_cli(&work, &["bootstrap", "--commit"]);
    assert_eq!(rc, 0, "bootstrap failed: {boot}");
    assert_eq!(boot["ok"], true);
    assert_eq!(boot["committed"], true);
    assert_eq!(boot["written"].as_array().unwrap().len(), 28);
    git(&work, &["push", "origin", "main"]);

    // Second bootstrap without --force skips all existing files.
    let (rc2, boot2) = run_cli(&work, &["bootstrap"]);
    assert_eq!(rc2, 0);
    assert_eq!(boot2["written"].as_array().unwrap().len(), 0);
    assert_eq!(boot2["skipped"].as_array().unwrap().len(), 28);

    // Local directory validation and repo validation pass.
    let (rc_dir, val_dir) = run_cli(&work, &["validate", "--policy", "--dir", ".zzzops"]);
    assert_eq!(rc_dir, 0);
    assert_eq!(val_dir["ok"], true);
    let caps: Vec<&str> = val_dir["engine"]["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        caps.len() >= 17,
        "expected >= 17 capabilities, got {:?}",
        caps
    );
    for expected in [
        "blocked_findings",
        "quality_layer",
        "check_receipts",
        "factory_supervisor",
    ] {
        assert!(caps.contains(&expected), "missing capability {expected}");
    }

    // Open zzzops/policy/* branch pauses mutations (exit 4) while --policy-ref previews read-only.
    git(&work, &["checkout", "-b", "zzzops/policy/tighten"]);
    std::fs::write(
        work.join("goal.json"),
        r#"{"title":"G1","spec":"Test goal"}"#,
    )
    .unwrap();
    git(&work, &["checkout", "main"]);

    let (rc_new, new_err) = run_cli(&work, &["new", "--file", "goal.json"]);
    assert_eq!(rc_new, 4);
    assert_eq!(new_err["error"]["code"], "policy_branch");

    let (rc_prev, prev_val) = run_cli(
        &work,
        &["validate", "--policy-ref", "zzzops/policy/tighten"],
    );
    assert_eq!(rc_prev, 0, "preview validate failed: {prev_val}");
    assert_eq!(prev_val["ok"], true);
}
