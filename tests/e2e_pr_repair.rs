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

#[test]
fn pr_base_conflict_resolved_on_implement_submit_advances_to_run_tests() {
    let (_tmp, _bare, work) = setup_remote_and_clone();

    // PR branch modifies src/a.txt.
    git(&work, &["checkout", "-b", "pr-44"]);
    std::fs::write(work.join("src/a.txt"), "pr-change\n").unwrap();
    git(&work, &["add", "src/a.txt"]);
    git(&work, &["commit", "-m", "feat: pr change"]);
    let pr_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/44/head"]);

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
            "title": "Repair PR #44",
            "spec": "Resolve conflict in src/a.txt",
            "graph": "pr_repair",
            "links": {
                "pr": {
                    "number": 44,
                    "head_sha": pr_head,
                    "head_repo": "contrib/repo",
                    "head_ref": "pr-44",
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

    let (rc_pr_base, pr_base_out) = run_cli(
        &work,
        &[
            "start",
            "--as",
            "agent:test",
            &gid.to_string(),
            "pr_base",
        ],
    );
    assert_eq!(rc_pr_base, 0, "start pr_base failed: {pr_base_out}");

    // Start implement and capture the live finding id from the card.
    let (rc_impl_start, impl_start_out) = run_cli(
        &work,
        &[
            "start",
            "--as",
            "agent:test",
            &gid.to_string(),
            "implement",
        ],
    );
    assert_eq!(
        rc_impl_start, 0,
        "start implement failed: {impl_start_out}"
    );
    let attempt = impl_start_out["attempt"].as_u64().unwrap();
    let corrections = impl_start_out["corrections"]
        .as_array()
        .expect("corrections array");
    assert_eq!(corrections.len(), 1);
    let fid = corrections[0]["id"].as_str().unwrap().to_string();

    // Resolve the conflict in the goal worktree and commit.
    let wt = work.join(".zzzops/worktrees").join(format!("g{gid}"));
    let merge_res = StdCommand::new("git")
        .current_dir(&wt)
        .args(["merge", "--no-edit", "main"])
        .output()
        .unwrap();
    assert!(!merge_res.status.success(), "expected conflict on merge");
    std::fs::write(wt.join("src/a.txt"), "resolved-change\n").unwrap();
    git(&wt, &["add", "src/a.txt"]);
    git(&wt, &["commit", "--no-edit"]);

    // Submit implement answering the upstream pr_base finding with "fixed: ...".
    let out_file = work.join("impl_out.json");
    std::fs::write(
        &out_file,
        serde_json::to_string_pretty(&json!({
            "summary": "Merged main and resolved conflict in src/a.txt",
            "responses": {
                fid: "fixed: merged main and resolved conflict in src/a.txt"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc_sub, sub_out) = run_cli(
        &work,
        &[
            "submit",
            "--as",
            "agent:test",
            "--attempt",
            &attempt.to_string(),
            "--output",
            "impl_out.json",
            &gid.to_string(),
            "implement",
        ],
    );
    assert_eq!(rc_sub, 0, "submit implement failed: {sub_out}");
    assert_eq!(sub_out["node_ok"], true);

    // Verify pr_base finding is now marked resolved.
    let (rc_show, show_out) = run_cli(&work, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    assert_eq!(
        show_out["document"]["records"]["pr_base"]["findings"][0]["status"],
        "resolved"
    );

    // Verify `next` shows `run_tests` eligible and NOT `implement` reopened.
    let (rc_next, next_out) = run_cli(&work, &["next", "--json"]);
    assert_eq!(rc_next, 0, "next failed: {next_out}");
    let actions = next_out["actions"]
        .as_array()
        .expect("actions array");
    let action_nodes: Vec<&str> = actions
        .iter()
        .filter_map(|e| e["node"].as_str())
        .collect();
    assert!(
        action_nodes.contains(&"run_tests"),
        "expected run_tests eligible, got: {action_nodes:?}"
    );
    assert!(
        !action_nodes.contains(&"implement"),
        "implement should not be reopened, got: {action_nodes:?}"
    );
}

#[test]
fn pr_base_rerun_on_updated_head_sha_resets_worktree() {
    let (_tmp, _bare, work) = setup_remote_and_clone();

    // Initial PR commit.
    git(&work, &["checkout", "-b", "pr-45"]);
    std::fs::write(work.join("src/feature.txt"), "v1\n").unwrap();
    git(&work, &["add", "src/feature.txt"]);
    git(&work, &["commit", "-m", "feat: v1"]);
    let head_v1 = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/45/head"]);

    // Second PR commit.
    std::fs::write(work.join("src/feature.txt"), "v2\n").unwrap();
    git(&work, &["add", "src/feature.txt"]);
    git(&work, &["commit", "-m", "feat: v2"]);
    let head_v2 = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/45/head"]);

    // Bootstrap main.
    git(&work, &["checkout", "main"]);
    let (rc_boot, boot) = run_cli(&work, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
    git(&work, &["push", "origin", "main"]);
    let base_tip = git(&work, &["rev-parse", "HEAD"]);

    let goal_path = work.join("goal.json");
    std::fs::write(
        &goal_path,
        serde_json::to_string_pretty(&json!({
            "title": "Repair PR #45",
            "spec": "Update worktree on new head_sha",
            "graph": "pr_repair",
            "links": {
                "pr": {
                    "number": 45,
                    "head_sha": head_v1,
                    "head_repo": "contrib/repo",
                    "head_ref": "pr-45",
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

    // First pr_base run on head_v1.
    let (rc_s1, s1_out) = run_cli(
        &work,
        &["start", "--as", "agent:test", &gid.to_string(), "pr_base"],
    );
    assert_eq!(rc_s1, 0, "first pr_base failed: {s1_out}");
    let wt = work.join(".zzzops/worktrees").join(format!("g{gid}"));
    let wt_head_1 = git(&wt, &["rev-parse", "HEAD"]);

    // Update goal's links.pr.head_sha to head_v2 so pr_base becomes stale and re-runs.
    let git_repo = zzzzops::git::runner::Git::discover(&work, "zzzops").unwrap();
    let state = zzzzops::git::store::load_state(
        &git_repo,
        None,
        None,
        None,
        zzzzops::ops::KNOWN_OPS,
    )
    .unwrap();
    let mut doc = state.goals[&gid].clone();
    doc["links"]["pr"]["head_sha"] = json!(head_v2);
    zzzzops::git::store::write_goal_cas(
        &git_repo,
        state.remote.as_deref(),
        gid,
        Some(&state.goal_tips[&gid]),
        &doc,
        "test",
        "update pr head_sha",
    )
    .unwrap();

    // Second pr_base run on head_v2 must reset worktree to head_v2 and merge main.
    let (rc_s2, s2_out) = run_cli(
        &work,
        &["start", "--as", "agent:test", &gid.to_string(), "pr_base"],
    );
    assert_eq!(rc_s2, 0, "second pr_base failed: {s2_out}");
    assert_eq!(s2_out["output"]["pr_head"], head_v2);
    let wt_head_2 = git(&wt, &["rev-parse", "HEAD"]);
    assert_ne!(wt_head_1, wt_head_2, "worktree HEAD must move on new head_sha");
    let parents_line = git(&wt, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parents: Vec<&str> = parents_line.split_whitespace().collect();
    assert_eq!(parents.len(), 3, "expected merge commit, got: {parents_line}");
    assert_eq!(parents[1], head_v2);
    assert_eq!(parents[2], base_tip);
    assert_eq!(std::fs::read_to_string(wt.join("src/feature.txt")).unwrap(), "v2\n");
}

#[test]
fn pr_base_offline_skips_fetch_when_head_sha_exists_locally() {
    let (_tmp, _bare, work) = setup_remote_and_clone();

    git(&work, &["checkout", "-b", "pr-46"]);
    std::fs::write(work.join("src/feature.txt"), "offline-ok\n").unwrap();
    git(&work, &["add", "src/feature.txt"]);
    git(&work, &["commit", "-m", "feat: offline"]);
    let pr_head = git(&work, &["rev-parse", "HEAD"]);
    // Do NOT push refs/pull/46/head to origin; online fetch would fail with Remote error.
    git(&work, &["checkout", "main"]);
    let (rc_boot, boot) = run_cli(&work, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
    git(&work, &["push", "origin", "main"]);

    let goal_path = work.join("goal.json");
    std::fs::write(
        &goal_path,
        serde_json::to_string_pretty(&json!({
            "title": "Repair PR #46",
            "spec": "Offline mode with local head_sha",
            "graph": "pr_repair",
            "links": {
                "pr": {
                    "number": 46,
                    "head_sha": pr_head,
                    "head_repo": "contrib/repo",
                    "head_ref": "pr-46",
                    "base_ref": "main",
                    "is_fork": true
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc_new, new_out) = run_cli(&work, &["--offline", "new", "--file", "goal.json"]);
    assert_eq!(rc_new, 0, "new failed: {new_out}");
    let gid = new_out["goal"].as_u64().unwrap();

    let (rc_start, start_out) = run_cli(
        &work,
        &[
            "--offline",
            "start",
            "--as",
            "agent:test",
            &gid.to_string(),
            "pr_base",
        ],
    );
    assert_eq!(rc_start, 0, "offline start pr_base failed: {start_out}");
    assert_eq!(start_out["ok"], true);
    assert_eq!(start_out["op_ok"], true);
}

#[test]
fn pr_base_offline_returns_not_ready_when_head_sha_missing_locally() {
    let (_tmp, _bare, work) = setup_remote_and_clone();

    let (rc_boot, boot) = run_cli(&work, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
    git(&work, &["push", "origin", "main"]);

    let missing_sha = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    let goal_path = work.join("goal.json");
    std::fs::write(
        &goal_path,
        serde_json::to_string_pretty(&json!({
            "title": "Repair PR #47",
            "spec": "Offline mode with missing head_sha",
            "graph": "pr_repair",
            "links": {
                "pr": {
                    "number": 47,
                    "head_sha": missing_sha,
                    "head_repo": "contrib/repo",
                    "head_ref": "pr-47",
                    "base_ref": "main",
                    "is_fork": true
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc_new, new_out) = run_cli(&work, &["--offline", "new", "--file", "goal.json"]);
    assert_eq!(rc_new, 0, "new failed: {new_out}");
    let gid = new_out["goal"].as_u64().unwrap();

    let (rc_start, start_out) = run_cli(
        &work,
        &[
            "--offline",
            "start",
            "--as",
            "agent:test",
            &gid.to_string(),
            "pr_base",
        ],
    );
    assert_ne!(rc_start, 0, "expected failure for missing head_sha");
    assert_eq!(start_out["error"]["code"], "not_ready");
}
