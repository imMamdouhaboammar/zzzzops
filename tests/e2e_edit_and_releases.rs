use assert_cmd::Command;
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = StdCommand::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {:?} failed", args);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn setup_with_branching() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("remote.git");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(
        tmp.path(),
        &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["config", "user.name", "Release Bot"]);
    git(&work, &["config", "user.email", "rel@example.com"]);
    git(&work, &["checkout", "-b", "main"]);
    std::fs::write(work.join("README.md"), "# releases\n").unwrap();
    git(&work, &["add", "README.md"]);
    git(&work, &["commit", "-m", "init"]);
    git(&work, &["branch", "production"]);
    git(&work, &["push", "-u", "origin", "main", "production"]);
    (tmp, work)
}

fn zrun(work: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(work)
        .env("ZZZOPS_NOW", "1760000500")
        .args(args)
        .output()
        .unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    (rc, val)
}

#[test]
fn edit_preview_hold_release_lines_and_mcp_roundtrip() {
    let (tmp, work) = setup_with_branching();
    assert_eq!(zrun(&work, &["bootstrap", "--commit"]).0, 0);

    // Enable branching in POLICY.json.
    let mut pol: Value =
        serde_json::from_str(&std::fs::read_to_string(work.join(".zzzops/POLICY.json")).unwrap())
            .unwrap();
    pol["settings"]["branching"] = json!({
        "production_branch": "production",
        "release_prefix": "release/",
        "hotfix_prefix": "hotfix/"
    });
    std::fs::write(
        work.join(".zzzops/POLICY.json"),
        serde_json::to_string_pretty(&pol).unwrap(),
    )
    .unwrap();
    git(&work, &["add", ".zzzops/POLICY.json"]);
    git(&work, &["commit", "-m", "enable release branching"]);
    git(&work, &["push", "origin", "main"]);

    let gf = tmp.path().join("g.json");
    std::fs::write(
        &gf,
        json!({"title": "Edit me", "spec": "Original spec"}).to_string(),
    )
    .unwrap();
    assert_eq!(zrun(&work, &["new", "--file", gf.to_str().unwrap()]).0, 0);

    // Start design so live lease exists, then preview edit changing spec.
    assert_eq!(
        zrun(&work, &["start", "1", "design", "--as", "claude:e1"]).0,
        0
    );
    let (rc_prev, prev) = zrun(&work, &["edit", "1", "--set", r#"spec="Updated spec""#]);
    assert_eq!(rc_prev, 0);
    assert_eq!(prev["preview"], true);
    assert_eq!(
        prev["live_leases_on_changed_nodes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Apply hold with --base from `show`.
    let (_, shown) = zrun(&work, &["show", "1", "--json"]);
    let base = shown["commit"].as_str().unwrap().to_string();
    let (rc_hold, held) = zrun(
        &work,
        &["edit", "1", "--set", r#"state="held""#, "--base", &base],
    );
    assert_eq!(rc_hold, 0, "edit hold failed: {held}");
    assert_eq!(held["preview"], false);

    // Release cut, insert preview & apply, hotfix start.
    let ans = tmp.path().join("ans.json");
    std::fs::write(
        &ans,
        json!({"decision": "approved", "quote": "cut", "decided_by": "owner"}).to_string(),
    )
    .unwrap();
    let (rc_cut, cut) = zrun(
        &work,
        &["release", "cut", "2", "--answer", ans.to_str().unwrap()],
    );
    assert_eq!(rc_cut, 0, "release cut failed: {cut}");
    assert_eq!(cut["branch"], "release/2");

    let (rc_ip, ip) = zrun(&work, &["release", "insert", "2.1", "--from", "2"]);
    assert_eq!(rc_ip, 0);
    assert_eq!(ip["preview"], true);
    let (rc_ia, ia) = zrun(
        &work,
        &[
            "release",
            "insert",
            "2.10",
            "--from",
            "2",
            "--answer",
            ans.to_str().unwrap(),
        ],
    );
    assert_eq!(rc_ia, 0, "release insert failed: {ia}");
    assert_eq!(ia["branch"], "release/2.10");

    let (rc_hf, hf) = zrun(
        &work,
        &["hotfix", "start", "hf1", "--answer", ans.to_str().unwrap()],
    );
    assert_eq!(rc_hf, 0, "hotfix start failed: {hf}");
    assert_eq!(hf["branch"], "hotfix/hf1");

    // Verify stdio MCP server JSON-RPC 2.0 roundtrip.
    let mut child = StdCommand::new(assert_cmd::cargo::cargo_bin("zzzzops"))
        .current_dir(&work)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{{}}}}"#
        )
        .unwrap();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zzzzops_validate","arguments":{{"policy":true}}}}}}"#).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = stdout_str
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "zzzzops");
    let tools: Vec<&str> = lines[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        tools.len() >= 15,
        "expected >= 15 MCP tools, got {:?}",
        tools
    );
    for expected in [
        "zzzzops_bootstrap",
        "zzzzops_next",
        "zzzzops_show",
        "zzzzops_validate",
        "zzzzops_quality_scan",
        "zzzzops_factory_tick",
    ] {
        assert!(tools.contains(&expected), "missing MCP tool {expected}");
    }
    let val_text = lines[2]["result"]["content"][0]["text"].as_str().unwrap();
    let val_json: Value = serde_json::from_str(val_text).unwrap();
    assert_eq!(val_json["ok"], true);
}
