use assert_cmd::Command;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command as StdCommand;
use std::sync::Mutex;
use std::time::Duration;
use tempfile::TempDir;
use zzzzops::git::ci_gate::{wait_mergeable, MergeReadiness};

static GH_ENV_LOCK: Mutex<()> = Mutex::new(());

fn write_fake_gh(dir: &Path, name: &str, script: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn with_gh_bin<F: FnOnce()>(gh_bin: &Path, f: F) {
    let _guard = GH_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = std::env::var_os("ZZZOPS_GH_BIN");
    std::env::set_var("ZZZOPS_GH_BIN", gh_bin);
    f();
    match prev {
        Some(v) => std::env::set_var("ZZZOPS_GH_BIN", v),
        None => std::env::remove_var("ZZZOPS_GH_BIN"),
    }
}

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

fn zrun(work: &Path, gh_bin: Option<&Path>, args: &[&str]) -> (i32, Value) {
    let mut cmd = Command::cargo_bin("zzzzops").unwrap();
    cmd.current_dir(work)
        .env("ZZZOPS_NOW", "1760000100")
        .env("ZZZOPS_CI_TIMEOUT_MS", "2000")
        .env("ZZZOPS_CI_POLL_MS", "20");
    if let Some(gh) = gh_bin {
        cmd.env("ZZZOPS_GH_BIN", gh);
    }
    let out = cmd.args(args).output().unwrap();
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

fn drive_pr_repair_through_tests(
    work: &Path,
    gh_bin: Option<&Path>,
    links_pr: Value,
    make_code_change: bool,
) -> (u64, String) {
    if !work.join(".zzzops").exists() {
        let (rc_boot, boot) = zrun(work, gh_bin, &["bootstrap", "--commit"]);
        assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
        git(work, &["push", "origin", "main"]);
    }

    let goal_path = work.join("goal.json");
    std::fs::write(
        &goal_path,
        serde_json::to_string_pretty(&json!({
            "title": "Repair PR",
            "spec": "Fix PR cleanly",
            "graph": "pr_repair",
            "links": { "pr": links_pr }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc_new, new_out) = zrun(work, gh_bin, &["new", "--file", "goal.json"]);
    assert_eq!(rc_new, 0, "new failed: {new_out}");
    let gid = new_out["goal"].as_u64().unwrap();

    let (rc_base, base_out) = zrun(
        work,
        gh_bin,
        &["start", "--as", "agent:test", &gid.to_string(), "pr_base"],
    );
    assert_eq!(rc_base, 0, "pr_base failed: {base_out}");

    let (rc_impl_start, impl_start) = zrun(
        work,
        gh_bin,
        &["start", "--as", "agent:test", &gid.to_string(), "implement"],
    );
    assert_eq!(rc_impl_start, 0, "start implement failed: {impl_start}");
    let impl_attempt = impl_start["attempt"].as_u64().unwrap().to_string();

    let wt = work.join(".zzzops/worktrees").join(format!("g{gid}"));
    let repaired_head = if make_code_change {
        std::fs::write(wt.join("src/fix.txt"), "repaired\n").unwrap();
        git(&wt, &["add", "src/fix.txt"]);
        git(&wt, &["commit", "-m", "fix: repair PR"]);
        git(&wt, &["rev-parse", "HEAD"])
    } else {
        String::new()
    };

    let impl_file = work.join("impl_out.json");
    std::fs::write(
        &impl_file,
        serde_json::to_string(&json!({ "summary": "Fixed PR" })).unwrap(),
    )
    .unwrap();
    let (rc_impl_sub, impl_sub) = zrun(
        work,
        gh_bin,
        &[
            "submit",
            "--as",
            "agent:test",
            "--attempt",
            &impl_attempt,
            "--output",
            impl_file.to_str().unwrap(),
            &gid.to_string(),
            "implement",
        ],
    );
    assert_eq!(rc_impl_sub, 0, "submit implement failed: {impl_sub}");

    let (rc_chk, chk_out) = zrun(
        work,
        gh_bin,
        &["start", "--as", "agent:chk", &gid.to_string(), "run_tests"],
    );
    assert_eq!(rc_chk, 0, "run_tests failed: {chk_out}");

    // Review and filter
    let (rc_rev_start, rev_start) = zrun(
        work,
        gh_bin,
        &[
            "start",
            "--as",
            "agent:rev",
            &gid.to_string(),
            "review_impl",
        ],
    );
    assert_eq!(rc_rev_start, 0, "start review_impl failed: {rev_start}");
    let rev_attempt = rev_start["attempt"].as_u64().unwrap().to_string();
    let rev_file = work.join("rev_out.json");
    std::fs::write(
        &rev_file,
        serde_json::to_string(&json!({
            "decision": "approved",
            "summary": "LGTM",
            "findings": []
        }))
        .unwrap(),
    )
    .unwrap();
    let (rc_rev_sub, rev_sub) = zrun(
        work,
        gh_bin,
        &[
            "submit",
            "--as",
            "agent:rev",
            "--attempt",
            &rev_attempt,
            "--output",
            rev_file.to_str().unwrap(),
            &gid.to_string(),
            "review_impl",
        ],
    );
    assert_eq!(rc_rev_sub, 0, "submit review_impl failed: {rev_sub}");

    let (rc_flt_start, flt_start) = zrun(
        work,
        gh_bin,
        &[
            "start",
            "--as",
            "agent:flt",
            &gid.to_string(),
            "filter_impl",
        ],
    );
    assert_eq!(rc_flt_start, 0, "start filter_impl failed: {flt_start}");
    let flt_attempt = flt_start["attempt"].as_u64().unwrap().to_string();
    let flt_file = work.join("flt_out.json");
    std::fs::write(
        &flt_file,
        serde_json::to_string(&json!({
            "summary": "No findings",
            "verdicts": {}
        }))
        .unwrap(),
    )
    .unwrap();
    let (rc_flt_sub, flt_sub) = zrun(
        work,
        gh_bin,
        &[
            "submit",
            "--as",
            "agent:flt",
            "--attempt",
            &flt_attempt,
            "--output",
            flt_file.to_str().unwrap(),
            &gid.to_string(),
            "filter_impl",
        ],
    );
    assert_eq!(rc_flt_sub, 0, "submit filter_impl failed: {flt_sub}");

    (gid, repaired_head)
}

#[test]
fn gate_ready_when_clean() {
    let tmp = TempDir::new().unwrap();
    let head = "1111111111111111111111111111111111111111";
    let gh = write_fake_gh(
        tmp.path(),
        "gh-clean",
        &format!(
            r#"#!/bin/sh
echo '{{"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","headRefOid":"{head}","statusCheckRollup":[{{"name":"ci","status":"COMPLETED","conclusion":"SUCCESS"}}]}}'
"#
        ),
    );
    with_gh_bin(&gh, || {
        let res = wait_mergeable(
            tmp.path(),
            10,
            head,
            Duration::from_millis(500),
            Duration::from_millis(10),
        )
        .unwrap();
        assert_eq!(res, MergeReadiness::Ready);
    });
}

#[test]
fn gate_reports_failed_check_names() {
    let tmp = TempDir::new().unwrap();
    let head = "2222222222222222222222222222222222222222";
    let gh = write_fake_gh(
        tmp.path(),
        "gh-failed",
        &format!(
            r#"#!/bin/sh
echo '{{"mergeable":"MERGEABLE","mergeStateStatus":"UNSTABLE","headRefOid":"{head}","statusCheckRollup":[{{"name":"unit-tests","status":"COMPLETED","conclusion":"SUCCESS"}},{{"name":"lint","status":"COMPLETED","conclusion":"FAILURE"}},{{"name":"e2e","status":"COMPLETED","conclusion":"TIMED_OUT"}}]}}'
"#
        ),
    );
    with_gh_bin(&gh, || {
        let res = wait_mergeable(
            tmp.path(),
            11,
            head,
            Duration::from_millis(500),
            Duration::from_millis(10),
        )
        .unwrap();
        match res {
            MergeReadiness::ChecksFailed(names) => {
                assert!(names.contains(&"lint".to_string()), "got: {names:?}");
                assert!(names.contains(&"e2e".to_string()), "got: {names:?}");
                assert!(!names.contains(&"unit-tests".to_string()), "got: {names:?}");
            }
            other => panic!("expected ChecksFailed, got: {other:?}"),
        }
    });
}

#[test]
fn gate_detects_head_moved() {
    let tmp = TempDir::new().unwrap();
    let expected = "3333333333333333333333333333333333333333";
    let actual = "4444444444444444444444444444444444444444";
    let gh = write_fake_gh(
        tmp.path(),
        "gh-moved",
        &format!(
            r#"#!/bin/sh
echo '{{"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","headRefOid":"{actual}","statusCheckRollup":[]}}'
"#
        ),
    );
    with_gh_bin(&gh, || {
        let res = wait_mergeable(
            tmp.path(),
            12,
            expected,
            Duration::from_millis(500),
            Duration::from_millis(10),
        )
        .unwrap();
        assert_eq!(
            res,
            MergeReadiness::HeadMoved {
                now: actual.to_string()
            }
        );
    });
}

#[test]
fn gate_times_out_on_pending() {
    let tmp = TempDir::new().unwrap();
    let head = "5555555555555555555555555555555555555555";
    let gh = write_fake_gh(
        tmp.path(),
        "gh-pending",
        &format!(
            r#"#!/bin/sh
echo '{{"mergeable":"UNKNOWN","mergeStateStatus":"UNKNOWN","headRefOid":"{head}","statusCheckRollup":[{{"name":"ci","status":"IN_PROGRESS","conclusion":null}}]}}'
"#
        ),
    );
    with_gh_bin(&gh, || {
        let res = wait_mergeable(
            tmp.path(),
            13,
            head,
            Duration::from_millis(60),
            Duration::from_millis(15),
        )
        .unwrap();
        assert_eq!(res, MergeReadiness::TimedOut);
    });
}

#[test]
fn publish_same_repo_refuses_when_head_moved() {
    let (tmp, bare, work) = setup_remote_and_clone();

    // Create PR branch pr-5 and push to origin + refs/pull/5/head.
    git(&work, &["checkout", "-b", "pr-5"]);
    std::fs::write(work.join("src/pr.txt"), "pr v1\n").unwrap();
    git(&work, &["add", "src/pr.txt"]);
    git(&work, &["commit", "-m", "feat: pr v1"]);
    let orig_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/heads/pr-5"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/5/head"]);

    git(&work, &["checkout", "main"]);
    let (gid, _repaired_head) = drive_pr_repair_through_tests(
        &work,
        None,
        json!({
            "number": 5,
            "head_sha": orig_head,
            "head_ref": "pr-5",
            "base_ref": "main",
            "is_fork": false,
            "url": "https://github.com/example/repo/pull/5"
        }),
        true,
    );

    // Simulate a human pushing a new commit to origin/pr-5 before zzzzops publishes.
    let human_clone = tmp.path().join("human");
    git(
        tmp.path(),
        &[
            "clone",
            bare.to_str().unwrap(),
            human_clone.to_str().unwrap(),
        ],
    );
    git(&human_clone, &["config", "user.name", "Human"]);
    git(&human_clone, &["config", "user.email", "human@example.com"]);
    git(&human_clone, &["checkout", "pr-5"]);
    std::fs::write(human_clone.join("src/human.txt"), "human edit\n").unwrap();
    git(&human_clone, &["add", "src/human.txt"]);
    git(&human_clone, &["commit", "-m", "chore: human commit"]);
    let human_head = git(&human_clone, &["rev-parse", "HEAD"]);
    git(&human_clone, &["push", "origin", "HEAD:refs/heads/pr-5"]);

    let log_file = tmp.path().join("gh-same-moved.log");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-same",
        &format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\necho '{{\"mergeable\":\"MERGEABLE\",\"mergeStateStatus\":\"CLEAN\",\"headRefOid\":\"dummy\",\"statusCheckRollup\":[]}}'\n",
            log_file.display()
        ),
    );

    let (rc_pub, pub_out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_ne!(
        rc_pub, 0,
        "expected refusal when remote head moved: {pub_out}"
    );
    assert_eq!(pub_out["ok"], false);
    assert_eq!(
        pub_out["error"]["code"], "claim_lost",
        "expected claim_lost: {pub_out}"
    );
    assert!(
        !log_file.exists(),
        "gh must not be called when push_cas fails before wait_mergeable, got: {:?}",
        std::fs::read_to_string(&log_file)
    );

    // Remote tip must remain at the human commit.
    let remote_tip = git(&work, &["ls-remote", "origin", "refs/heads/pr-5"]);
    assert!(
        remote_tip.starts_with(&human_head),
        "remote tip changed unexpectedly: {remote_tip} vs {human_head}"
    );
}

#[test]
fn publish_fork_opens_companion_pr() {
    let (tmp, _bare, work) = setup_remote_and_clone();

    // Create fork PR branch pr-7 and push to refs/pull/7/head.
    git(&work, &["checkout", "-b", "pr-7"]);
    std::fs::write(work.join("src/pr.txt"), "fork pr\n").unwrap();
    git(&work, &["add", "src/pr.txt"]);
    git(&work, &["commit", "-m", "feat: fork pr"]);
    let orig_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/7/head"]);

    git(&work, &["checkout", "main"]);
    let (gid, repaired_head) = drive_pr_repair_through_tests(
        &work,
        None,
        json!({
            "number": 7,
            "head_sha": orig_head,
            "head_repo": "contrib/repo",
            "head_ref": "pr-7",
            "base_ref": "main",
            "is_fork": true,
            "url": "https://github.com/example/repo/pull/7"
        }),
        true,
    );

    let log_file = tmp.path().join("gh-calls.log");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-fork",
        &format!(
            r#"#!/bin/sh
echo "$*" >> "{log}"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if echo "$*" | grep -q "mergeable"; then
    echo '{{"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","headRefOid":"{repaired_head}","statusCheckRollup":[]}}'
    exit 0
  fi
  exit 1
fi
if [ "$1" = "pr" ] && [ "$2" = "create" ]; then
  echo '{{"number": 70, "url": "https://github.com/example/repo/pull/70"}}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "comment" ]; then
  exit 0
fi
exit 0
"#,
            log = log_file.display()
        ),
    );

    let (rc_pub, pub_out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_eq!(rc_pub, 0, "publish fork failed: {pub_out}");
    assert_eq!(pub_out["op_ok"], true);
    assert_eq!(pub_out["output"]["companion"], true);
    assert_eq!(pub_out["output"]["pr"]["number"], 70);
    assert_eq!(pub_out["output"]["pr"]["head_branch"], "zzzops/pr/fork-7");
    assert_eq!(pub_out["output"]["pr"]["head_sha"], repaired_head);
    assert_eq!(
        pub_out["output"]["pr"]["url"],
        "https://github.com/example/repo/pull/70"
    );
    assert_eq!(pub_out["output"]["ci"]["ready"], true);

    let calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        calls.contains("pr create") && calls.contains("zzzops/pr/fork-7"),
        "expected pr create with companion branch, got:\n{calls}"
    );
    assert!(
        calls.contains("pr comment 7"),
        "expected pr comment on #7, got:\n{calls}"
    );

    let remote_tip = git(
        &work,
        &["ls-remote", "origin", "refs/heads/zzzops/pr/fork-7"],
    );
    assert!(
        remote_tip.starts_with(&repaired_head),
        "expected companion branch on remote at {repaired_head}, got: {remote_tip}"
    );
}

#[test]
fn gate_conflicting_returns_conflicting() {
    let tmp = TempDir::new().unwrap();
    let head = "6666666666666666666666666666666666666666";
    let gh = write_fake_gh(
        tmp.path(),
        "gh-conflict",
        &format!(
            r#"#!/bin/sh
echo '{{"mergeable":"CONFLICTING","mergeStateStatus":"DIRTY","headRefOid":"{head}","statusCheckRollup":[]}}'
"#
        ),
    );
    with_gh_bin(&gh, || {
        let res = wait_mergeable(
            tmp.path(),
            14,
            head,
            Duration::from_millis(500),
            Duration::from_millis(10),
        )
        .unwrap();
        assert_eq!(res, MergeReadiness::Conflicting);
    });
}

#[test]
fn publish_no_code_change_skips_push_and_gates_original_pr() {
    let (tmp, _bare, work) = setup_remote_and_clone();

    let (rc_boot, boot) = zrun(&work, None, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");
    git(&work, &["push", "origin", "main"]);

    git(&work, &["checkout", "-b", "pr-8"]);
    std::fs::write(work.join("src/pr.txt"), "pr no change\n").unwrap();
    git(&work, &["add", "src/pr.txt"]);
    git(&work, &["commit", "-m", "feat: pr8"]);
    let orig_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/8/head"]);

    git(&work, &["checkout", "main"]);
    let (gid, _) = drive_pr_repair_through_tests(
        &work,
        None,
        json!({
            "number": 8,
            "head_sha": orig_head,
            "head_repo": "contrib/repo",
            "head_ref": "pr-8",
            "base_ref": "main",
            "is_fork": true,
            "url": "https://github.com/example/repo/pull/8"
        }),
        false,
    );

    let log_file = tmp.path().join("gh-no-change.log");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-no-change",
        &format!(
            r#"#!/bin/sh
echo "$*" >> "{log}"
echo '{{"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","headRefOid":"{orig_head}","statusCheckRollup":[]}}'
"#,
            log = log_file.display()
        ),
    );

    let (rc_pub, pub_out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_eq!(rc_pub, 0, "publish no-change failed: {pub_out}");
    assert_eq!(pub_out["op_ok"], true);
    assert_eq!(pub_out["output"]["companion"], false);
    assert_eq!(pub_out["output"]["pr"]["number"], 8);
    assert_eq!(pub_out["output"]["pr"]["head_sha"], orig_head);
    assert_eq!(pub_out["output"]["ci"]["ready"], true);

    let calls = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        !calls.contains("pr create"),
        "must not create companion PR: {calls}"
    );
    let remote_fork = git(
        &work,
        &["ls-remote", "origin", "refs/heads/zzzops/pr/fork-8"],
    );
    assert!(
        remote_fork.is_empty(),
        "must not push companion branch: {remote_fork}"
    );
}

fn setup_same_repo_pr_repair(
    pr_num: u64,
    branch: &str,
) -> (TempDir, std::path::PathBuf, u64, String) {
    let (tmp, _bare, work) = setup_remote_and_clone();
    git(&work, &["checkout", "-b", branch]);
    std::fs::write(work.join("src/pr.txt"), "pr v1\n").unwrap();
    git(&work, &["add", "src/pr.txt"]);
    git(&work, &["commit", "-m", "feat: pr v1"]);
    let orig_head = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &["push", "origin", &format!("HEAD:refs/heads/{branch}")],
    );
    git(
        &work,
        &["push", "origin", &format!("HEAD:refs/pull/{pr_num}/head")],
    );
    git(&work, &["checkout", "main"]);
    let (gid, repaired_head) = drive_pr_repair_through_tests(
        &work,
        None,
        json!({
            "number": pr_num,
            "head_sha": orig_head,
            "head_ref": branch,
            "base_ref": "main",
            "is_fork": false,
            "url": format!("https://github.com/example/repo/pull/{pr_num}")
        }),
        true,
    );
    (tmp, work, gid, repaired_head)
}

#[test]
fn publish_same_repo_happy_path() {
    let (tmp, work, gid, repaired_head) = setup_same_repo_pr_repair(9, "pr-9");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-same-ok",
        &format!(
            "#!/bin/sh\necho '{{\"mergeable\":\"MERGEABLE\",\"mergeStateStatus\":\"CLEAN\",\"headRefOid\":\"{repaired_head}\",\"statusCheckRollup\":[{{\"name\":\"ci\",\"status\":\"COMPLETED\",\"conclusion\":\"SUCCESS\"}}]}}'\n"
        ),
    );
    let (rc_pub, pub_out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_eq!(rc_pub, 0, "publish same-repo failed: {pub_out}");
    assert_eq!(pub_out["op_ok"], true);
    assert_eq!(pub_out["output"]["companion"], false);
    assert_eq!(pub_out["output"]["pr"]["number"], 9);
    assert_eq!(pub_out["output"]["pr"]["head_branch"], "pr-9");
    assert_eq!(pub_out["output"]["pr"]["head_sha"], repaired_head);
    assert_eq!(pub_out["output"]["ci"]["ready"], true);

    let remote_tip = git(&work, &["ls-remote", "origin", "refs/heads/pr-9"]);
    assert!(
        remote_tip.starts_with(&repaired_head),
        "expected origin/pr-9 at {repaired_head}, got: {remote_tip}"
    );
}

#[test]
fn publish_readiness_checks_failed_records_implement_finding() {
    let (tmp, work, gid, repaired_head) = setup_same_repo_pr_repair(10, "pr-10");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-pub-fail",
        &format!(
            "#!/bin/sh\necho '{{\"mergeable\":\"MERGEABLE\",\"mergeStateStatus\":\"UNSTABLE\",\"headRefOid\":\"{repaired_head}\",\"statusCheckRollup\":[{{\"name\":\"clippy\",\"status\":\"COMPLETED\",\"conclusion\":\"FAILURE\"}}]}}'\n"
        ),
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_eq!(rc, 0, "expected op_ok=false outcome, got: {out}");
    assert_eq!(out["op_ok"], false);
    let (rc_show, show_out) = zrun(&work, None, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    let findings = show_out["document"]["records"]["publish"]["findings"]
        .as_array()
        .unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["target"], "implement");
    assert!(
        findings[0]["text"].as_str().unwrap().contains("clippy"),
        "expected failed check name in finding: {findings:?}"
    );
}

#[test]
fn publish_readiness_conflicting_records_implement_finding() {
    let (tmp, work, gid, repaired_head) = setup_same_repo_pr_repair(11, "pr-11");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-pub-conflict",
        &format!(
            "#!/bin/sh\necho '{{\"mergeable\":\"CONFLICTING\",\"mergeStateStatus\":\"DIRTY\",\"headRefOid\":\"{repaired_head}\",\"statusCheckRollup\":[]}}'\n"
        ),
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_eq!(rc, 0, "expected op_ok=false outcome, got: {out}");
    assert_eq!(out["op_ok"], false);
    let (rc_show, show_out) = zrun(&work, None, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    let findings = show_out["document"]["records"]["publish"]["findings"]
        .as_array()
        .unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["target"], "implement");
}

#[test]
fn publish_readiness_head_moved_refuses_conflict() {
    let (tmp, work, gid, _repaired_head) = setup_same_repo_pr_repair(12, "pr-12");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-pub-moved",
        "#!/bin/sh\necho '{\"mergeable\":\"MERGEABLE\",\"mergeStateStatus\":\"CLEAN\",\"headRefOid\":\"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\",\"statusCheckRollup\":[]}'\n",
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_ne!(rc, 0);
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"]["code"], "conflict", "got: {out}");
}

#[test]
fn publish_readiness_timed_out_refuses_not_ready() {
    let (tmp, work, gid, repaired_head) = setup_same_repo_pr_repair(13, "pr-13");
    let fake_gh = write_fake_gh(
        tmp.path(),
        "gh-pub-timeout",
        &format!(
            "#!/bin/sh\necho '{{\"mergeable\":\"UNKNOWN\",\"mergeStateStatus\":\"UNKNOWN\",\"headRefOid\":\"{repaired_head}\",\"statusCheckRollup\":[{{\"name\":\"ci\",\"status\":\"IN_PROGRESS\",\"conclusion\":null}}]}}'\n"
        ),
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:pub", &gid.to_string(), "publish"],
    );
    assert_ne!(rc, 0);
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"]["code"], "not_ready", "got: {out}");
}

fn drive_integrate_goal(work: &Path) -> u64 {
    let (rc_boot, boot) = zrun(work, None, &["bootstrap", "--commit"]);
    assert_eq!(rc_boot, 0, "bootstrap failed: {boot}");

    let wf_path = work.join(".zzzops/workflow.json");
    let mut wf: Value = serde_json::from_str(&std::fs::read_to_string(&wf_path).unwrap()).unwrap();
    wf["graphs"]["ci_int"] = json!({
        "description": "Minimal graph for git.integrate CI gate tests",
        "terminal": ["integrate"],
        "nodes": {
            "base": {
                "description": "Base",
                "kind": "op",
                "op": "git.base",
                "workspace": true,
                "stage": "delivery",
                "outputs": { "branch": "text", "base_commit": "text" }
            },
            "implement": {
                "description": "Implement",
                "kind": "agent",
                "capability": "bounded",
                "prompt": "implement.md",
                "workspace": true,
                "stage": "delivery",
                "inputs": { "base": { "from": "base.base_commit" } },
                "outputs": { "code": "checkpoint", "summary": "text" }
            },
            "integrate": {
                "description": "Integrate",
                "kind": "op",
                "op": "git.integrate",
                "workspace": true,
                "stage": "delivery",
                "inputs": {
                    "code": { "from": "implement.code.tree" },
                    "base": { "from": "base.base_commit" }
                },
                "outputs": { "pr": "object", "ci": "object" }
            }
        }
    });
    std::fs::write(&wf_path, serde_json::to_string_pretty(&wf).unwrap()).unwrap();
    git(work, &["add", ".zzzops/workflow.json"]);
    git(work, &["commit", "-m", "chore: add ci_int graph"]);
    git(work, &["push", "origin", "main"]);

    let goal_path = work.join("goal.json");
    std::fs::write(
        &goal_path,
        serde_json::to_string_pretty(&json!({
            "title": "Integrate CI gate test",
            "spec": "Verify git.integrate readiness outcomes",
            "graph": "ci_int"
        }))
        .unwrap(),
    )
    .unwrap();
    let (rc_new, new_out) = zrun(work, None, &["new", "--file", "goal.json"]);
    assert_eq!(rc_new, 0, "new failed: {new_out}");
    let gid = new_out["goal"].as_u64().unwrap();

    let (rc_base, base_out) = zrun(
        work,
        None,
        &["start", "--as", "agent:test", &gid.to_string(), "base"],
    );
    assert_eq!(rc_base, 0, "base failed: {base_out}");

    let (rc_impl_start, impl_start) = zrun(
        work,
        None,
        &["start", "--as", "agent:test", &gid.to_string(), "implement"],
    );
    assert_eq!(rc_impl_start, 0, "start implement failed: {impl_start}");
    let impl_attempt = impl_start["attempt"].as_u64().unwrap().to_string();

    let wt = work.join(".zzzops/worktrees").join(format!("g{gid}"));
    std::fs::write(wt.join("src/feat.txt"), "feature\n").unwrap();
    git(&wt, &["add", "src/feat.txt"]);
    git(&wt, &["commit", "-m", "feat: add feature"]);

    let impl_file = work.join("impl_out.json");
    std::fs::write(
        &impl_file,
        serde_json::to_string(&json!({ "summary": "Done" })).unwrap(),
    )
    .unwrap();
    let (rc_impl_sub, impl_sub) = zrun(
        work,
        None,
        &[
            "submit",
            "--as",
            "agent:test",
            "--attempt",
            &impl_attempt,
            "--output",
            impl_file.to_str().unwrap(),
            &gid.to_string(),
            "implement",
        ],
    );
    assert_eq!(rc_impl_sub, 0, "submit implement failed: {impl_sub}");
    gid
}

fn write_integrate_fake_gh(
    dir: &Path,
    name: &str,
    gid: u64,
    pr_view_body: &str,
) -> std::path::PathBuf {
    write_fake_gh(
        dir,
        name,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if echo "$*" | grep -q "mergeable"; then
    HEAD_OID=$(git rev-parse refs/heads/zzzops/pr/g{gid})
    {pr_view_body}
    exit 0
  fi
  exit 1
fi
if [ "$1" = "pr" ] && [ "$2" = "create" ]; then
  echo '{{"number": 99, "url": "https://github.com/example/repo/pull/99"}}'
  exit 0
fi
exit 0
"#
        ),
    )
}

#[test]
fn integrate_readiness_checks_failed_records_implement_finding() {
    let (tmp, _bare, work) = setup_remote_and_clone();
    let gid = drive_integrate_goal(&work);
    let fake_gh = write_integrate_fake_gh(
        tmp.path(),
        "gh-int-fail",
        gid,
        r#"echo "{\"mergeable\":\"MERGEABLE\",\"mergeStateStatus\":\"UNSTABLE\",\"headRefOid\":\"$HEAD_OID\",\"statusCheckRollup\":[{\"name\":\"cargo-test\",\"status\":\"COMPLETED\",\"conclusion\":\"FAILURE\"}]}""#,
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:int", &gid.to_string(), "integrate"],
    );
    assert_eq!(rc, 0, "expected op_ok=false outcome, got: {out}");
    assert_eq!(out["op_ok"], false);
    let (rc_show, show_out) = zrun(&work, None, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    let findings = show_out["document"]["records"]["integrate"]["findings"]
        .as_array()
        .unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["target"], "implement");
    assert!(
        findings[0]["text"].as_str().unwrap().contains("cargo-test"),
        "expected failed check name in finding: {findings:?}"
    );
}

#[test]
fn integrate_readiness_conflicting_records_implement_finding() {
    let (tmp, _bare, work) = setup_remote_and_clone();
    let gid = drive_integrate_goal(&work);
    let fake_gh = write_integrate_fake_gh(
        tmp.path(),
        "gh-int-conflict",
        gid,
        r#"echo "{\"mergeable\":\"CONFLICTING\",\"mergeStateStatus\":\"DIRTY\",\"headRefOid\":\"$HEAD_OID\",\"statusCheckRollup\":[]}""#,
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:int", &gid.to_string(), "integrate"],
    );
    assert_eq!(rc, 0, "expected op_ok=false outcome, got: {out}");
    assert_eq!(out["op_ok"], false);
    let (rc_show, show_out) = zrun(&work, None, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    let findings = show_out["document"]["records"]["integrate"]["findings"]
        .as_array()
        .unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["target"], "implement");
}

#[test]
fn integrate_readiness_head_moved_refuses_conflict() {
    let (tmp, _bare, work) = setup_remote_and_clone();
    let gid = drive_integrate_goal(&work);
    let fake_gh = write_integrate_fake_gh(
        tmp.path(),
        "gh-int-moved",
        gid,
        r#"echo '{"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","headRefOid":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef","statusCheckRollup":[]}'"#,
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:int", &gid.to_string(), "integrate"],
    );
    assert_ne!(rc, 0);
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"]["code"], "conflict", "got: {out}");
}

#[test]
fn integrate_readiness_timed_out_refuses_not_ready() {
    let (tmp, _bare, work) = setup_remote_and_clone();
    let gid = drive_integrate_goal(&work);
    let fake_gh = write_integrate_fake_gh(
        tmp.path(),
        "gh-int-timeout",
        gid,
        r#"echo "{\"mergeable\":\"UNKNOWN\",\"mergeStateStatus\":\"UNKNOWN\",\"headRefOid\":\"$HEAD_OID\",\"statusCheckRollup\":[{\"name\":\"ci\",\"status\":\"IN_PROGRESS\",\"conclusion\":null}]}""#,
    );
    let (rc, out) = zrun(
        &work,
        Some(&fake_gh),
        &["start", "--as", "agent:int", &gid.to_string(), "integrate"],
    );
    assert_ne!(rc, 0);
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"]["code"], "not_ready", "got: {out}");
}

#[test]
fn pr_publish_multi_round_fork_without_code_change_gates_companion_pr() {
    let (tmp, _bare, work) = setup_remote_and_clone();

    // Create a fork PR branch & commit.
    git(&work, &["checkout", "-b", "fork-pr-42"]);
    std::fs::write(work.join("src/fork.txt"), "fork v1\n").unwrap();
    git(&work, &["add", "src/fork.txt"]);
    git(&work, &["commit", "-m", "fork pr commit"]);
    let orig_sha = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/42/head"]);
    git(&work, &["checkout", "main"]);

    let (gid, fixed_sha) = drive_pr_repair_through_tests(
        &work,
        None,
        json!({
            "number": 42,
            "head_sha": orig_sha,
            "head_repo": "contributor/repo",
            "head_ref": "fork-pr-42",
            "base_ref": "main",
            "is_fork": true,
            "url": "https://github.com/example/repo/pull/42"
        }),
        true,
    );

    // Round 1: fake_gh creates companion PR #555, but returns CI failing so publish fails and reopens.
    let gh_calls = tmp.path().join("gh_calls.log");
    let fake_gh_r1 = tmp.path().join("gh-fork-r1");
    std::fs::write(
        &fake_gh_r1,
        format!(
            r#"#!/bin/sh
echo "$*" >> "{}"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if echo "$*" | grep -q "mergeable"; then
    echo '{{"mergeable":"MERGEABLE","mergeStateStatus":"UNSTABLE","headRefOid":"{fixed_sha}","statusCheckRollup":[{{"name":"ci","status":"COMPLETED","conclusion":"FAILURE"}}]}}'
    exit 0
  fi
  exit 1
fi
if [ "$1" = "pr" ] && [ "$2" = "create" ]; then
  echo '{{"number": 555, "url": "https://github.com/example/repo/pull/555"}}'
  exit 0
fi
exit 0
"#,
            gh_calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_gh_r1, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (rc_p1, out_p1) = zrun(
        &work,
        Some(&fake_gh_r1),
        &["start", "--as", "agent:pub1", &gid.to_string(), "publish"],
    );
    assert_eq!(rc_p1, 0, "round 1 publish failed: {out_p1}");
    assert_eq!(out_p1["op_ok"], false);

    // Round 1 CI failure recorded a finding on `implement`, reopening the repair loop.
    // Re-run implement (with NO code change) and review_impl, then run round 2 publish.
    let (rc_show1, show1) = zrun(&work, None, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show1, 0, "show1 failed: {show1}");
    let finding_id = show1["document"]["records"]["publish"]["findings"][0]["id"]
        .as_str()
        .expect("publish finding id")
        .to_string();

    let (rc_imp2_start, imp2_start) = zrun(
        &work,
        None,
        &["start", "--as", "agent:imp2", &gid.to_string(), "implement"],
    );
    assert_eq!(rc_imp2_start, 0, "start imp2 failed: {imp2_start}");
    let imp2_out = tmp.path().join("imp2_out.json");
    std::fs::write(
        &imp2_out,
        serde_json::to_vec(&json!({
            "summary": "No code change needed",
            "code": { "commit": fixed_sha },
            "responses": { finding_id: "fixed: transient CI failure" }
        }))
        .unwrap(),
    )
    .unwrap();
    let (rc_imp2_sub, imp2_sub) = zrun(
        &work,
        None,
        &[
            "submit",
            "--attempt",
            "2",
            "--as",
            "agent:imp2",
            &gid.to_string(),
            "implement",
            "--output",
            imp2_out.to_str().unwrap(),
        ],
    );
    assert_eq!(rc_imp2_sub, 0, "submit imp2 failed: {imp2_sub}");

    // Round 2: no code change! fake_gh ONLY returns MERGEABLE for PR #555 (and errors for #42).
    let gh_calls_r2 = tmp.path().join("gh_calls_r2.log");
    let fake_gh_r2 = tmp.path().join("gh-fork-r2");
    std::fs::write(
        &fake_gh_r2,
        format!(
            r#"#!/bin/sh
echo "$*" >> "{}"
if [ "$1" = "pr" ] && [ "$2" = "view" ] && [ "$3" = "555" ]; then
  echo '{{"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","headRefOid":"{fixed_sha}","statusCheckRollup":[{{"name":"ci","status":"COMPLETED","conclusion":"SUCCESS"}}]}}'
  exit 0
fi
echo "unexpected pr view target: $*" >&2
exit 1
"#,
            gh_calls_r2.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_gh_r2, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (rc_p2, out_p2) = zrun(
        &work,
        Some(&fake_gh_r2),
        &["start", "--as", "agent:pub2", &gid.to_string(), "publish"],
    );
    assert_eq!(rc_p2, 0, "round 2 publish failed: {out_p2}");
    assert_eq!(out_p2["op_ok"], true, "round 2 should pass: {out_p2}");

    let (rc_show, show_out) = zrun(&work, None, &["show", &gid.to_string(), "--json"]);
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    let pub_out = &show_out["document"]["records"]["publish"]["output"];
    assert_eq!(pub_out["companion"], true, "pub_out={pub_out}");
    assert_eq!(pub_out["pr"]["number"], 555, "pub_out={pub_out}");
    assert_eq!(pub_out["pr"]["head_sha"], fixed_sha, "pub_out={pub_out}");
}
