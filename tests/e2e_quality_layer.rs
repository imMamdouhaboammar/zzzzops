use assert_cmd::Command;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command as StdCommand;
use std::time::Instant;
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

fn setup_repo() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Quality Bot"]);
    git(&work, &["config", "user.email", "quality@example.com"]);
    std::fs::write(work.join("app.txt"), "ok\n").unwrap();
    git(&work, &["add", "app.txt"]);
    git(&work, &["commit", "-m", "init"]);
    (tmp, work)
}

fn zrun(work: &Path, args: &[&str]) -> (i32, Value) {
    zrun_env(work, &[], args)
}

fn zrun_env(work: &Path, extra_env: &[(&str, &str)], args: &[&str]) -> (i32, Value) {
    let mut cmd = Command::cargo_bin("zzzzops").unwrap();
    cmd.current_dir(work)
        .env("ZZZOPS_NOW", "1760001000")
        .env("ZZZOPS_BUILTIN_SCANNERS_ONLY", "1")
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    (rc, val)
}

#[test]
fn quality_scan_blocks_secrets_conflicts_and_workflow_risks_and_passes_when_clean() {
    let (_tmp, work) = setup_repo();
    assert_eq!(zrun(&work, &["bootstrap", "--commit"]).0, 0);

    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::create_dir_all(work.join(".github/workflows")).unwrap();
    let fake_secret = format!("AKIA{}", "IOSFODNN7EXAMPLE");
    std::fs::write(
        work.join("src/leak.ts"),
        format!("const k = \"{fake_secret}\";\n<<<<<<< HEAD\n"),
    )
    .unwrap();
    std::fs::write(
        work.join(".github/workflows/ci.yml"),
        "on: pull_request_target\njobs:\n  build:\n    steps:\n      - uses: actions/checkout@v4\n",
    )
    .unwrap();

    let (rc, bad) = zrun(&work, &["quality", "scan"]);
    assert_eq!(rc, 0);
    assert_eq!(bad["ok"], false);
    assert!(bad["report"]["blocking_findings"].as_u64().unwrap() >= 3);
    let serialized = bad.to_string();
    assert!(!serialized.contains(&fake_secret));
    assert!(serialized.contains("AKIA***LE"));

    // Fix all blocking hazards and re-scan.
    std::fs::write(work.join("src/leak.ts"), "export const ok = true;\n").unwrap();
    std::fs::write(
        work.join(".github/workflows/ci.yml"),
        "on: push\njobs:\n  build:\n    steps:\n      - uses: actions/checkout@0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();
    let (rc2, clean) = zrun(&work, &["quality", "scan"]);
    assert_eq!(rc2, 0);
    assert_eq!(clean["ok"], true, "expected clean report: {clean}");
    assert_eq!(clean["report"]["blocking_findings"], 0);
}

#[test]
fn checks_receipt_standing_done_means_attest_and_timeout_kill() {
    let (tmp, work) = setup_repo();
    assert_eq!(zrun(&work, &["bootstrap", "--commit"]).0, 0);

    let gf = tmp.path().join("goal.json");
    std::fs::write(
        &gf,
        json!({"title": "Quality lifecycle", "spec": "Test receipts and done means"}).to_string(),
    )
    .unwrap();
    assert_eq!(zrun(&work, &["new", "--file", gf.to_str().unwrap()]).0, 0);

    // Design with Done means section + approve + base + test_design + review_tests + implement.
    assert_eq!(
        zrun(&work, &["start", "1", "design", "--as", "claude:d1"]).0,
        0
    );
    let art = tmp.path().join("design.md");
    std::fs::write(
        &art,
        "# Design\n\n## Done means\n\n### 1. App check passes\nHow: `test -f app.txt` succeeds.\n\n### 2. Operator verifies staging deploy\nHow: Confirm HTTP 200 on staging.\n",
    )
    .unwrap();
    let out_f = tmp.path().join("out.json");
    std::fs::write(
        &out_f,
        json!({"summary": "Design with done means"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "design",
                "--attempt",
                "1",
                "--as",
                "claude:d1",
                "--output",
                out_f.to_str().unwrap(),
                "--artifact",
                art.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    // Approve design cleanly.
    assert_eq!(
        zrun(
            &work,
            &["start", "1", "review_design", "--as", "claude:rd1"]
        )
        .0,
        0
    );
    std::fs::write(
        &out_f,
        json!({"decision": "approved", "summary": "Ok", "scaffold_needed": false, "findings": []})
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "review_design",
                "--attempt",
                "1",
                "--as",
                "claude:rd1",
                "--output",
                out_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );
    assert_eq!(
        zrun(
            &work,
            &["start", "1", "adversary_design", "--as", "claude:ad1"]
        )
        .0,
        0
    );
    std::fs::write(
        &out_f,
        json!({"decision": "approved", "summary": "Ok", "findings": []}).to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "adversary_design",
                "--attempt",
                "1",
                "--as",
                "claude:ad1",
                "--output",
                out_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );
    assert_eq!(
        zrun(
            &work,
            &["start", "1", "filter_design", "--as", "claude:fd1"]
        )
        .0,
        0
    );
    std::fs::write(
        &out_f,
        json!({"summary": "Clean", "verdicts": {}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "filter_design",
                "--attempt",
                "1",
                "--as",
                "claude:fd1",
                "--output",
                out_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    let (_, nxt) = zrun(&work, &["next", "--goal", "1", "--all"]);
    let fp = nxt["needs_human"][0]["fp"].as_str().unwrap().to_string();
    let ans = tmp.path().join("ans.json");
    std::fs::write(
        &ans,
        json!({"decision": "approved", "quote": "go", "decided_by": "owner"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "answer",
                "1",
                "approve_design",
                "--fp",
                &fp,
                "--file",
                ans.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    assert_eq!(zrun(&work, &["start", "1", "base", "--as", "op:b1"]).0, 0);

    let (_, td_card) = zrun(&work, &["start", "1", "test_design", "--as", "claude:td1"]);
    let wt = Path::new(td_card["worktree"].as_str().unwrap()).to_path_buf();
    std::fs::write(wt.join("check.sh"), "#!/bin/sh\ntest -f app.txt\n").unwrap();
    git(&wt, &["add", "check.sh"]);
    git(&wt, &["commit", "-m", "test: check app"]);
    std::fs::write(
        &out_f,
        json!({"summary": "Tests ready", "commands": ["sh check.sh"], "cost": {"estimated_ms": 5}})
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "test_design",
                "--attempt",
                "1",
                "--as",
                "claude:td1",
                "--output",
                out_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    assert_eq!(
        zrun(&work, &["start", "1", "review_tests", "--as", "claude:rt1"]).0,
        0
    );
    std::fs::write(
        &out_f,
        json!({"decision": "approved", "summary": "Ok", "findings": []}).to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "review_tests",
                "--attempt",
                "1",
                "--as",
                "claude:rt1",
                "--output",
                out_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    assert_eq!(
        zrun(&work, &["start", "1", "implement", "--as", "claude:i1"]).0,
        0
    );
    std::fs::write(wt.join("app.txt"), "upgraded\n").unwrap();
    git(&wt, &["add", "app.txt"]);
    git(&wt, &["commit", "-m", "feat: upgrade"]);
    std::fs::write(&out_f, json!({"summary": "Implemented"}).to_string()).unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "implement",
                "--attempt",
                "1",
                "--as",
                "claude:i1",
                "--output",
                out_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    // Run checks -> saves CheckReceipt.
    let (rc_chk, chk) = zrun(&work, &["start", "1", "run_tests", "--as", "op:chk1"]);
    assert_eq!(rc_chk, 0, "checks failed: {chk}");
    assert_eq!(chk["op_ok"], true);
    assert!(chk["output"]["result"]["receipt_sha256"].is_string());

    let (rc_rec, recs) = zrun(&work, &["quality", "receipts", "1"]);
    assert_eq!(rc_rec, 0);
    assert_eq!(recs["receipts"][0]["standing"], "valid");

    // Verify done-means extraction + human-only attest enforcement.
    let (rc_dm, dm) = zrun(&work, &["done-means", "1"]);
    assert_eq!(rc_dm, 0);
    assert_eq!(dm["points"].as_array().unwrap().len(), 2);

    // Record done_verdicts via review_impl submit (point 1 = pass, point 2 = user).
    assert_eq!(
        zrun(&work, &["start", "1", "review_impl", "--as", "claude:ri1"]).0,
        0
    );
    let code_tree = chk["output"]["result"]["code_tree"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(
        &out_f,
        json!({
            "decision": "approved",
            "summary": "Verified",
            "findings": [],
            "done_verdicts": [
                {"point": 1, "status": "pass", "note": "check.sh passed", "code_tree": code_tree},
                {"point": 2, "status": "user", "note": "requires staging check", "code_tree": code_tree}
            ]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &[
                "submit",
                "1",
                "review_impl",
                "--attempt",
                "1",
                "--as",
                "claude:ri1",
                "--output",
                out_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    // Attesting automated point 1 must fail; attesting user point 2 must succeed.
    let (rc_bad_att, bad_att) = zrun(&work, &["attest", "1", "done:1", "fake pass"]);
    assert_eq!(rc_bad_att, 1);
    assert_eq!(bad_att["error"]["code"], "validation");

    let (rc_ok_att, ok_att) = zrun(&work, &["attest", "1", "done:2", "Confirmed HTTP 200"]);
    assert_eq!(rc_ok_att, 0, "attest failed: {ok_att}");
    assert_eq!(ok_att["attestation"]["item"], "done:2");

    // Modifying worktree code makes prior CheckReceipt stale.
    std::fs::write(wt.join("app.txt"), "mutated after check\n").unwrap();
    git(&wt, &["add", "app.txt"]);
    git(&wt, &["commit", "-m", "feat: post-check edit"]);
    let (_, recs2) = zrun(&work, &["quality", "receipts", "1"]);
    assert_eq!(recs2["receipts"][0]["standing"], "stale_code_changed");

    // Update policy verification command to `sleep 30`, reopen `run_tests`, and verify hard timeout kills quickly.
    let mut pol: Value =
        serde_json::from_str(&std::fs::read_to_string(work.join(".zzzops/POLICY.json")).unwrap())
            .unwrap();
    pol["settings"]["verification"]["commands"] = json!(["sleep 30"]);
    std::fs::write(
        work.join(".zzzops/POLICY.json"),
        serde_json::to_string_pretty(&pol).unwrap(),
    )
    .unwrap();
    git(&work, &["add", ".zzzops/POLICY.json"]);
    git(&work, &["commit", "-m", "set sleep verification command"]);
    assert_eq!(
        zrun(
            &work,
            &["reopen", "1", "run_tests", "--note", "test timeout"]
        )
        .0,
        0
    );

    let t0 = Instant::now();
    let (rc_to, to_res) = zrun_env(
        &work,
        &[("ZZZOPS_CHECK_TIMEOUT_MS", "350")],
        &["start", "1", "run_tests", "--as", "op:chk2"],
    );
    assert_eq!(rc_to, 0, "timed out run_tests start failed: {to_res}");
    assert_eq!(to_res["op_ok"], false);
    let cmds = to_res["output"]["result"]["commands"].as_array().unwrap();
    assert!(
        cmds.iter().any(|c| c["timed_out"] == true),
        "expected timed_out command in {cmds:?}"
    );
    assert!(t0.elapsed().as_secs_f64() < 3.0);
}
