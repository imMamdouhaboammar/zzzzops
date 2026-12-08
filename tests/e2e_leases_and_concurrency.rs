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
    assert!(out.status.success(), "git {:?} failed", args);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn setup() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("remote.git");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(
        tmp.path(),
        &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["config", "user.name", "Lease Bot"]);
    git(&work, &["config", "user.email", "lease@example.com"]);
    git(&work, &["checkout", "-b", "main"]);
    std::fs::write(work.join("README.md"), "# lease test\n").unwrap();
    git(&work, &["add", "README.md"]);
    git(&work, &["commit", "-m", "init"]);
    git(&work, &["push", "-u", "origin", "main"]);
    (tmp, work)
}

fn zrun_at(work: &Path, now: &str, args: &[&str]) -> (i32, Value) {
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(work)
        .env("ZZZOPS_NOW", now)
        .args(args)
        .output()
        .unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    (rc, val)
}

#[test]
fn lease_claim_renew_abandon_reclaim_and_expiry() {
    let (tmp, work) = setup();
    assert_eq!(
        zrun_at(&work, "1760000000", &["bootstrap", "--commit"]).0,
        0
    );
    git(&work, &["push", "origin", "main"]);

    let gf = tmp.path().join("g.json");
    std::fs::write(
        &gf,
        json!({"title": "Lease test", "spec": "Test leases"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        zrun_at(
            &work,
            "1760000000",
            &["new", "--file", gf.to_str().unwrap()]
        )
        .0,
        0
    );

    // Worker 1 claims design.
    let (rc, card1) = zrun_at(
        &work,
        "1760000010",
        &["start", "1", "design", "--as", "claude:w1"],
    );
    assert_eq!(rc, 0);
    assert_eq!(card1["attempt"], 1);

    // Worker 2 cannot steal active lease.
    let (rc2, err2) = zrun_at(
        &work,
        "1760000020",
        &["start", "1", "design", "--as", "claude:w2"],
    );
    assert_eq!(rc2, 1);
    assert_eq!(err2["error"]["code"], "lease_held");

    // Worker 1 renews without input drift.
    let (rc_ren, ren) = zrun_at(
        &work,
        "1760000100",
        &["renew", "1", "design", "--attempt", "1"],
    );
    assert_eq!(rc_ren, 0);
    assert_eq!(ren["inputs_changed"], false);

    // Abandon marks lease abandoned -> plain start refused, --reclaim succeeds as attempt 2.
    let (rc_ab, ab) = zrun_at(
        &work,
        "1760000200",
        &["abandon", "1", "design", "--attempt", "1"],
    );
    assert_eq!(rc_ab, 0);
    assert!(ab["restart"].as_str().unwrap().contains("--reclaim"));

    let (rc_plain, _) = zrun_at(
        &work,
        "1760000210",
        &["start", "1", "design", "--as", "claude:w2"],
    );
    assert_eq!(rc_plain, 1);

    let (rc_rec, card2) = zrun_at(
        &work,
        "1760000220",
        &["start", "1", "design", "--as", "claude:w2", "--reclaim"],
    );
    assert_eq!(rc_rec, 0);
    assert_eq!(card2["attempt"], 2);

    // Old attempt 1 submit is rejected with claim_lost (exit 3).
    let out_f = tmp.path().join("out.json");
    std::fs::write(&out_f, json!({"summary": "late"}).to_string()).unwrap();
    let (rc_late, late_err) = zrun_at(
        &work,
        "1760000230",
        &[
            "submit",
            "1",
            "design",
            "--attempt",
            "1",
            "--as",
            "claude:w1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc_late, 3);
    assert_eq!(late_err["error"]["code"], "claim_lost");

    // Advance time past 120-minute TTL -> lease expires and is reclaimable.
    let (rc_exp, card3) = zrun_at(
        &work,
        "1760020000",
        &["start", "1", "design", "--as", "claude:w3", "--reclaim"],
    );
    assert_eq!(rc_exp, 0);
    assert_eq!(card3["attempt"], 3);
}
