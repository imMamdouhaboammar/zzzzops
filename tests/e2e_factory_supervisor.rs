use assert_cmd::Command;
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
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

fn setup_factory_repo() -> (
    TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("remote.git");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(
        tmp.path(),
        &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["config", "user.name", "Factory Bot"]);
    git(&work, &["config", "user.email", "factory@example.com"]);
    git(&work, &["checkout", "-b", "main"]);
    std::fs::write(work.join("app.txt"), "v0\n").unwrap();
    git(&work, &["add", "app.txt"]);
    git(&work, &["commit", "-m", "init"]);
    git(&work, &["push", "-u", "origin", "main"]);

    let fake_gh = tmp.path().join("fake-gh");
    std::fs::write(
        &fake_gh,
        r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then exit 1; fi
if [ "$1" = "pr" ] && [ "$2" = "create" ]; then
  echo '{"number": 99, "url": "https://github.com/example/repo/pull/99"}'
  exit 0
fi
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Deterministic script worker driving every agent node cleanly.
    let worker_script = tmp.path().join("worker.sh");
    std::fs::write(
        &worker_script,
        r#"#!/bin/sh
set -e
case "$ZZZOPS_NODE" in
  design)
    printf '# Design\n\n## Done means\n\n### 1. Greeting updated\nHow: app.txt contains hello.\n' > "$ZZZOPS_ARTIFACT_FILE"
    printf '{"summary":"Factory design"}' > "$ZZZOPS_OUT_FILE"
    ;;
  review_design)
    printf '{"decision":"approved","summary":"Clean design","scaffold_needed":false,"findings":[]}' > "$ZZZOPS_OUT_FILE"
    ;;
  adversary_design|review_tests|review_impl)
    printf '{"decision":"approved","summary":"Approved","findings":[]}' > "$ZZZOPS_OUT_FILE"
    ;;
  filter_design|filter_impl)
    printf '{"summary":"No findings","verdicts":{}}' > "$ZZZOPS_OUT_FILE"
    ;;
  test_design)
    printf '#!/bin/sh\ngrep -q hello app.txt\n' > test_hello.sh
    git add test_hello.sh
    git commit -m "test: greeting check" >/dev/null
    printf '{"summary":"Greeting test","commands":["sh test_hello.sh"],"cost":{"estimated_ms":5}}' > "$ZZZOPS_OUT_FILE"
    ;;
  implement)
    printf 'hello factory\n' > app.txt
    git add app.txt
    git commit -m "feat: hello factory" >/dev/null
    printf '{"summary":"Implemented greeting"}' > "$ZZZOPS_OUT_FILE"
    ;;
  *)
    printf '{"summary":"ok"}' > "$ZZZOPS_OUT_FILE"
    ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&worker_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    (tmp, work, fake_gh, worker_script)
}

fn zrun(work: &Path, fake_gh: &Path, worker_script: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(work)
        .env("ZZZOPS_GH_BIN", fake_gh)
        .env("ZZZOPS_NOW", "1760003000")
        .env("ZZZOPS_BUILTIN_SCANNERS_ONLY", "1")
        .env("ZZZOPS_ADAPTER_CMD", worker_script)
        .args(args)
        .output()
        .unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    (rc, val)
}

#[test]
fn autonomous_factory_drives_full_goal_lifecycle_and_mcp_tools() {
    let (tmp, work, fake_gh, worker_script) = setup_factory_repo();
    assert_eq!(
        zrun(&work, &fake_gh, &worker_script, &["bootstrap", "--commit"]).0,
        0
    );
    git(&work, &["push", "origin", "main"]);

    let gf = tmp.path().join("goal.json");
    std::fs::write(
        &gf,
        json!({"title": "Autonomous Factory Goal", "spec": "Run full factory pipeline"})
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &fake_gh,
            &worker_script,
            &["new", "--file", gf.to_str().unwrap()]
        )
        .0,
        0
    );

    // Phase 1: Factory autonomously drives design -> review_design -> adversary_design -> filter_design, pausing at approve_design.
    let (rc1, run1) = zrun(
        &work,
        &fake_gh,
        &worker_script,
        &[
            "factory",
            "run",
            "--adapter",
            "script",
            "--interval-ms",
            "10",
            "--max-cycles",
            "10",
            "--stop-when-idle",
        ],
    );
    assert_eq!(rc1, 0, "factory run 1 failed: {run1}");
    assert_eq!(run1["stopped_reason"], "idle");
    assert_eq!(run1["total_failed"], 0);

    // Human approves design.
    let (_, nxt1) = zrun(
        &work,
        &fake_gh,
        &worker_script,
        &["next", "--goal", "1", "--all"],
    );
    assert_eq!(nxt1["needs_human"][0]["node"], "approve_design");
    let fp1 = nxt1["needs_human"][0]["fp"].as_str().unwrap().to_string();
    let ans_f = tmp.path().join("ans.json");
    std::fs::write(
        &ans_f,
        json!({"decision": "approved", "quote": "proceed", "decided_by": "owner"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun(
            &work,
            &fake_gh,
            &worker_script,
            &[
                "answer",
                "1",
                "approve_design",
                "--fp",
                &fp1,
                "--file",
                ans_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    // Phase 2: Factory autonomously drives base -> test_design -> review_tests -> implement -> run_tests -> review_impl -> filter_impl -> integrate, pausing at approve_merge.
    let (rc2, run2) = zrun(
        &work,
        &fake_gh,
        &worker_script,
        &[
            "factory",
            "run",
            "--adapter",
            "script",
            "--interval-ms",
            "10",
            "--max-cycles",
            "15",
            "--stop-when-idle",
        ],
    );
    assert_eq!(rc2, 0, "factory run 2 failed: {run2}");
    assert_eq!(run2["total_failed"], 0, "unexpected failures: {run2}");

    // Human approves merge.
    let (_, nxt2) = zrun(
        &work,
        &fake_gh,
        &worker_script,
        &["next", "--goal", "1", "--all"],
    );
    assert_eq!(nxt2["needs_human"][0]["node"], "approve_merge");
    let fp2 = nxt2["needs_human"][0]["fp"].as_str().unwrap().to_string();
    assert_eq!(
        zrun(
            &work,
            &fake_gh,
            &worker_script,
            &[
                "answer",
                "1",
                "approve_merge",
                "--fp",
                &fp2,
                "--file",
                ans_f.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    // Phase 3: Single factory tick completes `merge` and closes the goal.
    let (rc3, tick3) = zrun(
        &work,
        &fake_gh,
        &worker_script,
        &["factory", "tick", "--ops-only"],
    );
    assert_eq!(rc3, 0, "factory tick 3 failed: {tick3}");
    assert_eq!(tick3["succeeded"], 1);

    let (_, shown) = zrun(&work, &fake_gh, &worker_script, &["show", "1", "--json"]);
    assert_eq!(shown["document"]["state"], "closed");

    // Watchdog heartbeat & event log exist.
    assert!(work
        .join(".zzzops/runtime/factory-heartbeat.json")
        .is_file());
    assert!(work.join(".zzzops/runtime/events.jsonl").is_file());

    let (rc_st, st) = zrun(&work, &fake_gh, &worker_script, &["factory", "status"]);
    assert_eq!(rc_st, 0);
    assert!(st["heartbeat"]["timestamp"].is_number());
    assert!(!st["recent_events"].as_array().unwrap().is_empty());

    // MCP roundtrip for new tools: doctor, memory, quality_scan, factory_tick.
    let mut child = StdCommand::new(assert_cmd::cargo::cargo_bin("zzzzops"))
        .current_dir(&work)
        .env("ZZZOPS_BUILTIN_SCANNERS_ONLY", "1")
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zzzzops_doctor","arguments":{{}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zzzzops_memory","arguments":{{"action":"add","kind":"pattern","title":"Factory MCP","body":"Tested via MCP"}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zzzzops_quality_scan","arguments":{{}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zzzzops_factory_tick","arguments":{{"dry_run":true}}}}}}"#
        )
        .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);
    for line in lines {
        let txt = line["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(txt).unwrap();
        assert_eq!(parsed["ok"], true, "mcp tool failed: {parsed}");
    }
}
