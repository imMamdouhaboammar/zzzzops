use assert_cmd::Command;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use tempfile::TempDir;
use zzzzops::ci::comment::render_status_comment;
use zzzzops::ci::event::{classify, CiEvent};
use zzzzops::schema::SPEC_LIMIT;

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/events")
        .join(name);
    let raw = std::fs::read(&path).expect("fixture exists");
    serde_json::from_slice(&raw).expect("valid fixture json")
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

fn setup_repo(bootstrap: bool) -> (TempDir, PathBuf, PathBuf, PathBuf, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("remote.git");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare", "-b", "main"]);
    git(
        tmp.path(),
        &["clone", bare.to_str().unwrap(), work.to_str().unwrap()],
    );
    git(&work, &["config", "user.name", "CI Bot"]);
    git(&work, &["config", "user.email", "ci@example.com"]);
    git(&work, &["checkout", "-b", "main"]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::write(work.join("src/app.txt"), "v0\n").unwrap();
    git(&work, &["add", "src/app.txt"]);
    git(&work, &["commit", "-m", "init"]);
    git(&work, &["push", "-u", "origin", "main"]);

    let gh_state = tmp.path().join("gh-state");
    std::fs::create_dir_all(&gh_state).unwrap();
    let fake_gh = tmp.path().join("fake-gh");
    std::fs::write(
        &fake_gh,
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys

state_dir = os.environ["FAKE_GH_STATE_DIR"]
calls_file = os.path.join(state_dir, "calls.jsonl")
comments_file = os.path.join(state_dir, "comments.json")

args = sys.argv[1:]
with open(calls_file, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(args) + "\n")

def load_comments():
    if not os.path.exists(comments_file):
        return []
    with open(comments_file, "r", encoding="utf-8") as fh:
        return json.load(fh)

def save_comments(items):
    with open(comments_file, "w", encoding="utf-8") as fh:
        json.dump(items, fh)

if len(args) >= 2 and args[0] == "pr" and args[1] == "view":
    if "--json" in args and "mergeable" in " ".join(args):
        mode = os.environ.get("FAKE_GH_CI_MODE", "clean")
        if mode == "failing":
            rollup = [{"name": "ci/lint", "status": "COMPLETED", "conclusion": "FAILURE"}]
        else:
            rollup = [{"name": "ci/test", "status": "COMPLETED", "conclusion": "SUCCESS"}]
        ref = os.environ.get("FAKE_GH_HEAD_REF", "")
        if ref:
            out = subprocess.check_output(
                ["git", "ls-remote", "origin", ref], text=True
            ).strip()
            head_oid = out.split()[0] if out else ""
        else:
            out = subprocess.check_output(
                ["git", "for-each-ref", "--format=%(objectname)", "refs/heads/zzzops/pr/"],
                text=True,
            ).strip().splitlines()
            head_oid = out[0] if out else ""
        print(json.dumps({
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "headRefOid": head_oid,
            "statusCheckRollup": rollup,
        }))
        sys.exit(0)
    sys.exit(1)

if len(args) >= 2 and args[0] == "pr" and args[1] == "create":
    print(json.dumps({"number": 99, "url": "https://github.com/example/repo/pull/99"}))
    sys.exit(0)

if len(args) >= 2 and args[0] == "pr" and args[1] == "ready":
    if os.environ.get("FAKE_GH_FAIL_PR_READY") == "1":
        sys.stderr.write("pr ready failed\n")
        sys.exit(1)
    sys.exit(0)

if len(args) >= 2 and args[0] == "pr" and args[1] == "merge":
    sys.stderr.write("merge forbidden\n")
    sys.exit(2)

if len(args) >= 2 and args[0] in ("issue", "pr") and args[1] == "comment":
    if os.environ.get("FAKE_GH_FAIL_COMMENT") == "1":
        sys.stderr.write("comment failed\n")
        sys.exit(1)
    body = ""
    if "--body" in args:
        idx = args.index("--body")
        if idx + 1 < len(args):
            body = args[idx + 1]
    comments = load_comments()
    cid = len(comments) + 101
    comments.append({"id": cid, "body": body, "target": args[2] if len(args) > 2 else ""})
    save_comments(comments)
    print(json.dumps({"id": cid}))
    sys.exit(0)

if len(args) >= 2 and args[0] == "api":
    method = "GET"
    if "--method" in args:
        idx = args.index("--method")
        if idx + 1 < len(args):
            method = args[idx + 1].upper()
    endpoint = next((a for a in args[1:] if a.startswith("repos/")), "")
    if method == "GET" and "/issues/" in endpoint and "/comments" in endpoint:
        print(json.dumps(load_comments()))
        sys.exit(0)
    if method == "PATCH" and "/issues/comments/" in endpoint:
        cid_str = endpoint.rstrip("/").split("/")[-1]
        cid = int(cid_str)
        body = ""
        for i, a in enumerate(args):
            if a == "-f" and i + 1 < len(args) and args[i + 1].startswith("body="):
                body = args[i + 1][5:]
            elif a.startswith("body="):
                body = a[5:]
        comments = load_comments()
        for c in comments:
            if c["id"] == cid:
                c["body"] = body
        save_comments(comments)
        print(json.dumps({"id": cid, "body": body}))
        sys.exit(0)

sys.exit(0)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let worker_script = tmp.path().join("worker.sh");
    std::fs::write(
        &worker_script,
        r#"#!/bin/sh
set -e
case "$ZZZOPS_NODE" in
  design)
    printf '# Design\n\n## Done means\n\n### 1. Hello endpoint\nHow: src/app.txt contains hello.\n' > "$ZZZOPS_ARTIFACT_FILE"
    printf '{"summary":"Issue design"}' > "$ZZZOPS_OUT_FILE"
    ;;
  review_design)
    printf '{"decision":"approved","summary":"Design approved","scaffold_needed":false,"findings":[]}' > "$ZZZOPS_OUT_FILE"
    ;;
  adversary_design|review_tests|review_impl)
    printf '{"decision":"approved","summary":"Approved","findings":[]}' > "$ZZZOPS_OUT_FILE"
    ;;
  filter_design|filter_impl)
    printf '{"summary":"No findings","verdicts":{}}' > "$ZZZOPS_OUT_FILE"
    ;;
  test_design)
    printf '#!/bin/sh\ngrep -q hello src/app.txt\n' > test_hello.sh
    git add test_hello.sh
    git commit -m "test: hello check" >/dev/null
    printf '{"summary":"Hello test","commands":["sh test_hello.sh"],"cost":{"estimated_ms":5}}' > "$ZZZOPS_OUT_FILE"
    ;;
  implement)
    if [ "${FAKE_PR_REPAIR:-0}" = "1" ]; then
      printf 'repaired %s\n' "$ZZZOPS_ATTEMPT" > src/repaired.txt
      git add src/repaired.txt
      if ! git diff --cached --quiet; then
        git commit -m "fix: repair PR attempt $ZZZOPS_ATTEMPT" >/dev/null
      fi
      python3 -c '
import json, os
with open(os.environ["ZZZOPS_CARD_FILE"], "r", encoding="utf-8") as fh:
    card = json.load(fh)
resps = {}
for item in card.get("corrections", []) or []:
    fid = item.get("id")
    if fid:
        resps[fid] = "fixed: addressed finding"
out = {"summary": "Repaired PR"}
if resps:
    out["responses"] = resps
with open(os.environ["ZZZOPS_OUT_FILE"], "w", encoding="utf-8") as fh:
    json.dump(out, fh)
'
    else
      printf 'hello world\n' > src/app.txt
      git add src/app.txt
      git commit -m "feat: hello world" >/dev/null
      printf '{"summary":"Implemented hello"}' > "$ZZZOPS_OUT_FILE"
    fi
    ;;
  *)
    printf '{"summary":"ok"}' > "$ZZZOPS_OUT_FILE"
    ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&worker_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    if bootstrap {
        let out = Command::cargo_bin("zzzzops")
            .unwrap()
            .current_dir(&work)
            .args(["bootstrap", "--commit"])
            .output()
            .unwrap();
        assert!(out.status.success(), "bootstrap failed");
        git(&work, &["push", "origin", "main"]);
    }

    (tmp, work, fake_gh, gh_state, worker_script)
}

fn read_gh_calls(gh_state: &Path) -> Vec<Vec<String>> {
    let path = gh_state.join("calls.jsonl");
    if !path.is_file() {
        return Vec::new();
    }
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Vec<String>>(l).unwrap())
        .collect()
}

fn read_gh_comments(gh_state: &Path) -> Vec<Value> {
    let path = gh_state.join("comments.json");
    if !path.is_file() {
        return Vec::new();
    }
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[allow(clippy::too_many_arguments)]
fn run_ci(
    work: &Path,
    fake_gh: &Path,
    gh_state: &Path,
    worker_script: Option<&Path>,
    event_name: &str,
    event_path: &Path,
    extra_env: &[(&str, &str)],
    extra_args: &[&str],
) -> (i32, Value, String) {
    let mut cmd = StdCommand::new(assert_cmd::cargo::cargo_bin("zzzzops"));
    cmd.current_dir(work)
        .env("ZZZOPS_GH_BIN", fake_gh)
        .env("FAKE_GH_STATE_DIR", gh_state)
        .env("ZZZOPS_NOW", "1760004000")
        .env("ZZZOPS_BUILTIN_SCANNERS_ONLY", "1")
        .env("ZZZOPS_CI_TIMEOUT_MS", "500")
        .env("ZZZOPS_CI_POLL_MS", "10")
        .env("GITHUB_EVENT_NAME", event_name)
        .env("GITHUB_EVENT_PATH", event_path)
        .env_remove("ZZZOPS_KEY_PRESENT")
        .env_remove("ZZZOPS_ADAPTER_CMD");
    if let Some(ws) = worker_script {
        cmd.env("ZZZOPS_ADAPTER_CMD", ws);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.arg("ci-run").arg("--json").args(extra_args);
    if std::env::var_os("TEST_LIVE_STDERR").is_some() {
        cmd.stderr(std::process::Stdio::inherit());
    }
    let out = cmd.output().unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let stdout_str = String::from_utf8_lossy(&out.stdout).to_string();
    let val: Value = serde_json::from_str(&stdout_str).unwrap_or_else(|e| {
        panic!("ci-run (rc={rc}) did not emit JSON ({e}):\nstdout: {stdout_str}\nstderr: {stderr}")
    });
    (rc, val, stderr)
}

#[test]
fn classify_issue_opened() {
    let payload = fixture("issue_opened.json");
    let ev = classify("issues", &payload, "zzzzops[bot]");
    match ev {
        CiEvent::IssueOpened {
            number,
            title,
            body,
            author,
        } => {
            assert_eq!(number, 12);
            assert_eq!(title, "Add hello endpoint");
            assert_eq!(body, "Please implement /hello returning world.");
            assert_eq!(author, "alice");
        }
        other => panic!("expected IssueOpened, got {other:?}"),
    }

    let mut reopened = payload.clone();
    reopened["action"] = json!("reopened");
    assert!(matches!(
        classify("issues", &reopened, "zzzzops[bot]"),
        CiEvent::IssueOpened { number: 12, .. }
    ));
}

#[test]
fn classify_bot_sender_ignored() {
    let payload = fixture("issue_bot_sender.json");
    assert_eq!(
        classify("issues", &payload, "zzzzops[bot]"),
        CiEvent::Ignore {
            reason: "bot_actor"
        }
    );

    let mut other_bot = payload.clone();
    other_bot["sender"] = json!({"login": "dependabot[bot]", "type": "Bot"});
    assert_eq!(
        classify("issues", &other_bot, "zzzzops[bot]"),
        CiEvent::Ignore {
            reason: "bot_actor"
        }
    );

    let mut matching_login = payload;
    matching_login["sender"] = json!({"login": "zzzzops[bot]", "type": "User"});
    assert_eq!(
        classify("issues", &matching_login, "zzzzops[bot]"),
        CiEvent::Ignore {
            reason: "bot_actor"
        }
    );
}

#[test]
fn classify_own_branch_ignored() {
    let payload = fixture("pr_own_branch.json");
    assert_eq!(
        classify("pull_request_target", &payload, "zzzzops[bot]"),
        CiEvent::Ignore {
            reason: "own_branch"
        }
    );
}

#[test]
fn classify_fork_pr_sets_is_fork() {
    let fork_payload = fixture("pr_fork_opened.json");
    match classify("pull_request_target", &fork_payload, "zzzzops[bot]") {
        CiEvent::PrUpdated { pr, author } => {
            assert_eq!(pr.number, 7);
            assert_eq!(pr.head_sha, "2222222222222222222222222222222222222222");
            assert_eq!(pr.head_repo, "contrib/repo");
            assert_eq!(pr.head_ref, "fix-bug");
            assert_eq!(pr.base_ref, "main");
            assert!(pr.is_fork);
            assert_eq!(author, "contrib");
        }
        other => panic!("expected PrUpdated, got {other:?}"),
    }

    let mut same_repo = fork_payload.clone();
    same_repo["pull_request"]["head"]["repo"] = json!({
        "full_name": "owner/repo",
        "fork": false
    });
    match classify("pull_request_target", &same_repo, "zzzzops[bot]") {
        CiEvent::PrUpdated { pr, .. } => {
            assert!(!pr.is_fork);
        }
        other => panic!("expected PrUpdated, got {other:?}"),
    }

    let skip_payload = fixture("issue_skip_label.json");
    assert_eq!(
        classify("issues", &skip_payload, "zzzzops[bot]"),
        CiEvent::Ignore {
            reason: "skip_label"
        }
    );

    let cmd_payload = fixture("issue_comment_cmd.json");
    match classify("issue_comment", &cmd_payload, "zzzzops[bot]") {
        CiEvent::Command {
            number,
            is_pr,
            text,
        } => {
            assert_eq!(number, 12);
            assert!(!is_pr);
            assert_eq!(text, "retry");
        }
        other => panic!("expected Command, got {other:?}"),
    }

    assert_eq!(
        classify(
            "push",
            &json!({"sender": {"login": "alice"}}),
            "zzzzops[bot]"
        ),
        CiEvent::Ignore {
            reason: "unsupported_event"
        }
    );
}

#[test]
fn missing_secret_comments_once_and_exits_zero() {
    let (tmp, work, fake_gh, gh_state, _) = setup_repo(false);
    let event_file = tmp.path().join("event.json");
    std::fs::write(
        &event_file,
        serde_json::to_vec(&fixture("issue_opened.json")).unwrap(),
    )
    .unwrap();

    // First run: creates sticky setup comment and exits 0.
    let (rc1, out1, _err1) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        None,
        "issues",
        &event_file,
        &[],
        &[],
    );
    assert_eq!(rc1, 0, "missing_secret should exit 0: {out1}");
    assert_eq!(out1["outcome"], "missing_secret");
    assert!(out1["goal"].is_null());

    // Second run: updates the existing sticky comment (PATCH) rather than creating a second one.
    let (rc2, out2, _err2) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        None,
        "issues",
        &event_file,
        &[],
        &[],
    );
    assert_eq!(rc2, 0, "second missing_secret should exit 0: {out2}");
    assert_eq!(out2["outcome"], "missing_secret");

    let calls = read_gh_calls(&gh_state);
    let create_calls: Vec<_> = calls
        .iter()
        .filter(|a| a.len() >= 2 && a[0] == "issue" && a[1] == "comment")
        .collect();
    let patch_calls: Vec<_> = calls
        .iter()
        .filter(|a| a.iter().any(|x| x == "PATCH"))
        .collect();
    assert_eq!(
        create_calls.len(),
        1,
        "expected 1 comment create: {calls:?}"
    );
    assert_eq!(patch_calls.len(), 1, "expected 1 comment edit: {calls:?}");

    let comments = read_gh_comments(&gh_state);
    assert_eq!(comments.len(), 1);
    let body = comments[0]["body"].as_str().unwrap();
    assert!(body.contains("<!-- zzzzops:setup -->"));
    assert!(body.contains("NVIDIA_API_KEY"));
}

#[test]
fn issue_run_parks_at_approve_merge_never_merges() {
    // Notice bootstrap=false: ci-run also bootstraps with commit: false when .zzzops/POLICY.json is absent.
    let (tmp, work, fake_gh, gh_state, worker_script) = setup_repo(false);
    let event_file = tmp.path().join("event.json");
    std::fs::write(
        &event_file,
        serde_json::to_vec(&fixture("issue_opened.json")).unwrap(),
    )
    .unwrap();

    let (rc, out, _err) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        Some(&worker_script),
        "issues",
        &event_file,
        &[("ZZZOPS_KEY_PRESENT", "1")],
        &["--adapter", "script"],
    );
    assert_eq!(rc, 0, "ci-run issue failed: {out}");
    assert_eq!(out["outcome"], "ready_for_merge");
    assert_eq!(out["goal"], 1);
    assert_eq!(out["pr_url"], "https://github.com/example/repo/pull/99");

    // `bootstrap` with `commit: false` wrote .zzzops/ without adding a commit on main.
    assert!(work.join(".zzzops/POLICY.json").is_file());
    assert_eq!(git(&work, &["rev-list", "--count", "HEAD"]), "1");

    // Verify fake gh saw `pr ready` and NEVER saw `pr merge`.
    let calls = read_gh_calls(&gh_state);
    assert!(
        calls
            .iter()
            .any(|a| a.len() >= 3 && a[0] == "pr" && a[1] == "ready" && a[2] == "99"),
        "expected gh pr ready 99: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|a| a.len() >= 2 && a[0] == "pr" && a[1] == "merge"),
        "pr merge must NEVER be called: {calls:?}"
    );

    // Sticky status comment on PR #99 includes summary, checks, QualityLayer, and Ready message.
    let comments = read_gh_comments(&gh_state);
    let pr_comment = comments
        .iter()
        .find(|c| c["target"] == "99")
        .expect("status comment posted on PR #99");
    let body = pr_comment["body"].as_str().unwrap();
    assert!(body.contains("<!-- zzzzops:status -->"));
    assert!(body.contains("Ready — merge is yours."));
    assert!(body.contains("test_hello.sh"));
    assert!(body.contains("QualityLayer"));

    // Goal is still open and parked at approve_merge.
    let next_out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(&work)
        .env("ZZZOPS_NOW", "1760004000")
        .args(["next", "--goal", "1", "--all"])
        .output()
        .unwrap();
    assert!(next_out.status.success());
    let next_val: Value = serde_json::from_slice(&next_out.stdout).unwrap();
    assert_eq!(next_val["actions"].as_array().unwrap().len(), 0);
    assert_eq!(next_val["needs_human"].as_array().unwrap().len(), 1);
    assert_eq!(next_val["needs_human"][0]["node"], "approve_merge");

    // zzzzops git refs pushed to remote.
    let remote_refs = git(&work, &["ls-remote", "origin", "refs/heads/zzzops/*"]);
    assert!(
        remote_refs.contains("refs/heads/zzzops/goal/g1"),
        "expected goal ref pushed to remote: {remote_refs}"
    );
    assert!(
        remote_refs.contains("refs/heads/zzzops/work/g1"),
        "expected work ref pushed to remote: {remote_refs}"
    );
}

#[test]
fn pr_run_is_idempotent_per_head_sha() {
    let (tmp, work, fake_gh, gh_state, worker_script) = setup_repo(true);

    // Create a PR commit and push to refs/pull/8/head and refs/heads/feat-pr8.
    git(&work, &["checkout", "-b", "feat-pr8"]);
    std::fs::write(work.join("src/pr.txt"), "pr v1\n").unwrap();
    git(&work, &["add", "src/pr.txt"]);
    git(&work, &["commit", "-m", "feat: pr v1"]);
    let sha1 = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &["push", "--force", "origin", "HEAD:refs/heads/feat-pr8"],
    );
    git(
        &work,
        &["push", "--force", "origin", "HEAD:refs/pull/8/head"],
    );
    git(&work, &["checkout", "main"]);

    let pr_event = |sha: &str| {
        json!({
            "action": "opened",
            "number": 8,
            "pull_request": {
                "number": 8,
                "title": "Fix PR #8",
                "body": "Repair this PR",
                "html_url": "https://github.com/example/repo/pull/8",
                "labels": [],
                "head": {
                    "ref": "feat-pr8",
                    "sha": sha,
                    "repo": {"full_name": "owner/repo", "fork": false}
                },
                "base": {
                    "ref": "main",
                    "repo": {"full_name": "owner/repo"}
                }
            },
            "repository": {"full_name": "owner/repo"},
            "sender": {"login": "bob", "type": "User"}
        })
    };

    let event_file = tmp.path().join("pr_event.json");
    std::fs::write(&event_file, serde_json::to_vec(&pr_event(&sha1)).unwrap()).unwrap();

    // Run 1 for sha1.
    let (rc1, out1, _) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        Some(&worker_script),
        "pull_request_target",
        &event_file,
        &[
            ("ZZZOPS_KEY_PRESENT", "1"),
            ("FAKE_PR_REPAIR", "1"),
            ("FAKE_GH_HEAD_REF", "refs/heads/feat-pr8"),
        ],
        &["--adapter", "script"],
    );
    assert_eq!(rc1, 0, "PR run 1 failed: {out1}");
    assert_eq!(out1["outcome"], "ready_for_merge");
    let gid1 = out1["goal"].as_u64().unwrap();

    // Run 2 for the exact same head_sha -> idempotent, reuses gid1, does not create gid2.
    let (rc2, out2, _) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        Some(&worker_script),
        "pull_request_target",
        &event_file,
        &[
            ("ZZZOPS_KEY_PRESENT", "1"),
            ("FAKE_PR_REPAIR", "1"),
            ("FAKE_GH_HEAD_REF", "refs/heads/feat-pr8"),
        ],
        &["--adapter", "script"],
    );
    assert_eq!(rc2, 0, "PR run 2 failed: {out2}");
    assert_eq!(out2["goal"].as_u64().unwrap(), gid1);
    assert_eq!(out2["outcome"], "ready_for_merge");

    // Advance PR head to sha2 -> creates a new goal and closes gid1 as superseded.
    git(&work, &["checkout", "feat-pr8"]);
    std::fs::write(work.join("src/pr.txt"), "pr v2\n").unwrap();
    git(&work, &["add", "src/pr.txt"]);
    git(&work, &["commit", "-m", "feat: pr v2"]);
    let sha2 = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &["push", "--force", "origin", "HEAD:refs/heads/feat-pr8"],
    );
    git(
        &work,
        &["push", "--force", "origin", "HEAD:refs/pull/8/head"],
    );
    git(&work, &["checkout", "main"]);

    std::fs::write(&event_file, serde_json::to_vec(&pr_event(&sha2)).unwrap()).unwrap();
    let (rc3, out3, _) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        Some(&worker_script),
        "pull_request_target",
        &event_file,
        &[
            ("ZZZOPS_KEY_PRESENT", "1"),
            ("FAKE_PR_REPAIR", "1"),
            ("FAKE_GH_HEAD_REF", "refs/heads/feat-pr8"),
        ],
        &["--adapter", "script"],
    );
    assert_eq!(rc3, 0, "PR run 3 failed: {out3}");
    let gid2 = out3["goal"].as_u64().unwrap();
    assert_ne!(gid2, gid1);

    let show1 = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(&work)
        .args(["show", &gid1.to_string(), "--json"])
        .output()
        .unwrap();
    let show1_val: Value = serde_json::from_slice(&show1.stdout).unwrap();
    assert_eq!(show1_val["document"]["state"], "closed");
    assert_eq!(show1_val["document"]["closed_reason"], "superseded");
}

#[test]
fn oversized_issue_body_is_truncated() {
    let (tmp, work, fake_gh, gh_state, worker_script) = setup_repo(true);
    let mut payload = fixture("issue_opened.json");
    let huge_body = "x".repeat(SPEC_LIMIT + 4096);
    payload["issue"]["body"] = json!(huge_body);

    let event_file = tmp.path().join("huge_issue.json");
    std::fs::write(&event_file, serde_json::to_vec(&payload).unwrap()).unwrap();

    let (rc, out, _) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        Some(&worker_script),
        "issues",
        &event_file,
        &[("ZZZOPS_KEY_PRESENT", "1")],
        &["--adapter", "script"],
    );
    assert_eq!(rc, 0, "oversized issue failed: {out}");
    let gid = out["goal"].as_u64().unwrap();

    let show = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(&work)
        .args(["show", &gid.to_string(), "--json"])
        .output()
        .unwrap();
    let show_val: Value = serde_json::from_slice(&show.stdout).unwrap();
    let spec = show_val["document"]["spec"].as_str().unwrap();
    assert!(
        spec.len() <= SPEC_LIMIT,
        "spec length {} > {SPEC_LIMIT}",
        spec.len()
    );
    assert!(
        spec.ends_with("\n[truncated by zzzzops]"),
        "expected trailing truncation line, got tail: {:?}",
        &spec[spec.len().saturating_sub(64)..]
    );
}

#[test]
fn max_repair_rounds_exhausted_reports_needs_human_with_failures() {
    let (tmp, work, fake_gh, gh_state, worker_script) = setup_repo(true);

    git(&work, &["checkout", "-b", "feat-pr9"]);
    std::fs::write(work.join("src/pr9.txt"), "pr9\n").unwrap();
    git(&work, &["add", "src/pr9.txt"]);
    git(&work, &["commit", "-m", "feat: pr9"]);
    let sha = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["push", "origin", "HEAD:refs/heads/feat-pr9"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/9/head"]);
    git(&work, &["checkout", "main"]);

    let event = json!({
        "action": "opened",
        "number": 9,
        "pull_request": {
            "number": 9,
            "title": "Failing CI PR #9",
            "body": "Keep trying up to max_repair_rounds",
            "html_url": "https://github.com/example/repo/pull/9",
            "labels": [],
            "head": {
                "ref": "feat-pr9",
                "sha": sha,
                "repo": {"full_name": "owner/repo", "fork": false}
            },
            "base": {"ref": "main", "repo": {"full_name": "owner/repo"}}
        },
        "repository": {"full_name": "owner/repo"},
        "sender": {"login": "bob", "type": "User"}
    });
    let event_file = tmp.path().join("pr9.json");
    std::fs::write(&event_file, serde_json::to_vec(&event).unwrap()).unwrap();

    let (rc, out, _) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        Some(&worker_script),
        "pull_request_target",
        &event_file,
        &[
            ("ZZZOPS_KEY_PRESENT", "1"),
            ("FAKE_PR_REPAIR", "1"),
            ("FAKE_GH_CI_MODE", "failing"),
            ("FAKE_GH_HEAD_REF", "refs/heads/feat-pr9"),
        ],
        &["--adapter", "script", "--max-repair-rounds", "1"],
    );
    assert_eq!(rc, 0, "needs_human run failed: {out}");
    assert_eq!(out["outcome"], "needs_human");

    let comments = read_gh_comments(&gh_state);
    assert!(!comments.is_empty(), "expected sticky status comment");
    let body = comments.last().unwrap()["body"].as_str().unwrap();
    assert!(body.contains("<!-- zzzzops:status -->"));
    assert!(
        body.contains("ci/lint"),
        "expected failing check name in comment: {body}"
    );
    assert!(!body.contains("Ready — merge is yours."));
}

#[test]
fn status_comment_explicitly_lists_not_checked_scanners_never_as_clean() {
    let doc = json!({
        "id": 1,
        "title": "Check quality rendering",
        "records": {
            "implement": {
                "output": {
                    "summary": "Updated handler"
                }
            },
            "run_tests": {
                "output": {
                    "result": {
                        "passed": true,
                        "commands_passed": true,
                        "quality_passed": true,
                        "commands": [
                            {"command": "cargo test", "exit_code": 0, "passed": true, "duration_ms": 42}
                        ],
                        "quality": {
                            "all_checked": false,
                            "passed": true,
                            "total_findings": 0,
                            "blocking_findings": 0,
                            "scans": [
                                {
                                    "kind": "secrets",
                                    "scanner": "builtin",
                                    "name": "builtin-secrets",
                                    "version": "1",
                                    "state": "clean",
                                    "scanned": 2,
                                    "findings": [],
                                    "not_checked": [],
                                    "elapsed_ms": 3
                                },
                                {
                                    "kind": "code",
                                    "scanner": "external",
                                    "name": "opengrep",
                                    "version": "0",
                                    "state": "not_checked",
                                    "scanned": 0,
                                    "findings": [],
                                    "not_checked": [
                                        {"path": null, "reason": "opengrep not found in PATH"}
                                    ],
                                    "elapsed_ms": 1
                                }
                            ]
                        }
                    }
                }
            }
        }
    });

    let rendered = render_status_comment(1, &doc, "ready_for_merge", None, &[]);
    assert!(rendered.contains("<!-- zzzzops:status -->"));
    assert!(rendered.contains("not_checked"));
    assert!(rendered.contains("opengrep"));
    assert!(rendered.contains("opengrep not found in PATH"));
    assert!(!rendered.contains("opengrep | clean"));
    assert!(!rendered.contains("| opengrep | code | clean"));
    assert!(rendered.contains("Ready — merge is yours."));
}

#[test]
fn push_zzzops_refs_runs_even_when_gh_exit_step_fails() {
    for fail_env in ["FAKE_GH_FAIL_PR_READY", "FAKE_GH_FAIL_COMMENT"] {
        let (tmp, work, fake_gh, gh_state, worker_script) = setup_repo(false);
        let event_file = tmp.path().join("issue.json");
        std::fs::write(
            &event_file,
            serde_json::to_vec(&fixture("issue_opened.json")).unwrap(),
        )
        .unwrap();

        let (rc, _out, _err) = run_ci(
            &work,
            &fake_gh,
            &gh_state,
            Some(&worker_script),
            "issues",
            &event_file,
            &[("ZZZOPS_KEY_PRESENT", "1"), (fail_env, "1")],
            &["--adapter", "script"],
        );
        assert_ne!(rc, 0, "expected non-zero exit when {fail_env}=1");

        let remote_refs = git(
            &work,
            &[
                "ls-remote",
                "origin",
                "refs/heads/zzzops/*",
                "refs/zzzops/*",
            ],
        );
        assert!(
            remote_refs.contains("refs/heads/zzzops/goal/g1"),
            "expected goal ref pushed to remote despite {fail_env}=1: {remote_refs}"
        );
        assert!(
            remote_refs.contains("refs/heads/zzzops/work/g1"),
            "expected work ref pushed to remote despite {fail_env}=1: {remote_refs}"
        );
    }
}

#[test]
fn ci_run_push_cas_race_returns_needs_human() {
    let (tmp, work, fake_gh, gh_state, _worker_script) = setup_repo(false);

    // Create a PR branch on origin with an initial commit.
    git(&work, &["checkout", "-b", "feat/race"]);
    std::fs::write(work.join("fix.txt"), "v1\n").unwrap();
    git(&work, &["add", "fix.txt"]);
    git(&work, &["commit", "-m", "pr commit"]);
    git(&work, &["push", "-u", "origin", "feat/race"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/77/head"]);
    let pr_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "main"]);

    // Worker updates fix.txt AND advances origin/feat/race behind push_cas's back.
    let race_worker = tmp.path().join("race_worker.sh");
    std::fs::write(
        &race_worker,
        r#"#!/bin/sh
set -e
case "$ZZZOPS_NODE" in
  implement)
    printf 'v2\n' > fix.txt
    git add fix.txt
    git commit -m "implement fix" >/dev/null
    # Simulate someone else pushing to origin/feat/race concurrently.
    TMP_CLONE=$(mktemp -d)
    git clone --branch feat/race "$(git -C "$ZZZOPS_WORKTREE" remote get-url origin)" "$TMP_CLONE" >/dev/null 2>&1
    git -C "$TMP_CLONE" config user.name "Other"
    git -C "$TMP_CLONE" config user.email "other@example.com"
    printf 'concurrent\n' > "$TMP_CLONE/other.txt"
    git -C "$TMP_CLONE" add other.txt
    git -C "$TMP_CLONE" commit -m "concurrent push" >/dev/null
    git -C "$TMP_CLONE" push origin feat/race >/dev/null 2>&1
    rm -rf "$TMP_CLONE"
    printf '{"summary":"Implemented"}' > "$ZZZOPS_OUT_FILE"
    ;;
  filter_*)
    printf '{"summary":"No findings","verdicts":{}}' > "$ZZZOPS_OUT_FILE"
    ;;
  *)
    printf '{"decision":"approved","summary":"ok","findings":[]}' > "$ZZZOPS_OUT_FILE"
    ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&race_worker, std::fs::Permissions::from_mode(0o755)).unwrap();

    let pr_event = tmp.path().join("pr_race.json");
    std::fs::write(
        &pr_event,
        serde_json::to_vec(&json!({
            "action": "opened",
            "sender": {"login": "alice", "type": "User"},
            "pull_request": {
                "number": 77,
                "title": "Fix race",
                "body": "Repair",
                "head": {
                    "sha": pr_head,
                    "ref": "feat/race",
                    "repo": {"full_name": "example/repo", "fork": false}
                },
                "base": {
                    "ref": "main",
                    "repo": {"full_name": "example/repo"}
                },
                "html_url": "https://github.com/example/repo/pull/77"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc, out, err) = run_ci(
        &work,
        &fake_gh,
        &gh_state,
        Some(&race_worker),
        "pull_request_target",
        &pr_event,
        &[("ZZZOPS_KEY_PRESENT", "1")],
        &["--adapter", "script"],
    );
    assert_eq!(
        rc, 0,
        "expected exit 0 (needs_human) on push_cas race, got rc={rc} out={out} err={err}"
    );
    assert_eq!(out["outcome"], "needs_human", "out={out}");
    let reason = out["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("atomic push lost race"),
        "expected atomic push lost race in reason, got: {reason}"
    );
}

#[test]
fn ci_run_command_retry_on_pr_without_goal_creates_pr_repair_goal() {
    let (tmp, work, _fake_gh, gh_state, worker_script) = setup_repo(false);

    git(&work, &["checkout", "-b", "feat/retry-pr"]);
    std::fs::write(work.join("retry.txt"), "v1\n").unwrap();
    git(&work, &["add", "retry.txt"]);
    git(&work, &["commit", "-m", "pr retry commit"]);
    git(&work, &["push", "-u", "origin", "feat/retry-pr"]);
    git(&work, &["push", "origin", "HEAD:refs/pull/88/head"]);
    let pr_head = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "main"]);

    let custom_gh = tmp.path().join("fake-gh-pr-view");
    std::fs::write(
        &custom_gh,
        format!(
            r#"#!/usr/bin/env python3
import json, os, subprocess, sys
args = sys.argv[1:]
if len(args) >= 2 and args[0] == "pr" and args[1] == "view":
    joined = " ".join(args)
    if "headRefName" in joined:
        print(json.dumps({{
            "number": 88,
            "headRefOid": "{pr_head}",
            "headRefName": "feat/retry-pr",
            "baseRefName": "main",
            "isCrossRepository": False,
            "headRepositoryOwner": {{"login": "example"}},
            "url": "https://github.com/example/repo/pull/88"
        }}))
        sys.exit(0)
    if "mergeable" in joined:
        out = subprocess.check_output(["git", "ls-remote", "origin", "refs/heads/feat/retry-pr"], text=True).strip()
        oid = out.split()[0] if out else ""
        print(json.dumps({{
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "headRefOid": oid,
            "statusCheckRollup": [{{"name": "ci/test", "status": "COMPLETED", "conclusion": "SUCCESS"}}]
        }}))
        sys.exit(0)
sys.exit(0)
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&custom_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let comment_event = tmp.path().join("pr_retry_comment.json");
    std::fs::write(
        &comment_event,
        serde_json::to_vec(&json!({
            "action": "created",
            "sender": {"login": "alice", "type": "User"},
            "issue": {
                "number": 88,
                "title": "Retry PR 88",
                "body": "Please retry",
                "user": {"login": "alice"},
                "pull_request": {
                    "html_url": "https://github.com/example/repo/pull/88"
                }
            },
            "comment": {
                "body": "/zzzzops retry"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (rc, out, err) = run_ci(
        &work,
        &custom_gh,
        &gh_state,
        Some(&worker_script),
        "issue_comment",
        &comment_event,
        &[("ZZZOPS_KEY_PRESENT", "1")],
        &["--adapter", "script"],
    );
    assert_eq!(rc, 0, "ci run failed: out={out} err={err}");
    assert_eq!(out["outcome"], "ready_for_merge", "out={out}");
    assert_eq!(out["goal"], 1, "expected new pr_repair goal 1, got {out}");
}
