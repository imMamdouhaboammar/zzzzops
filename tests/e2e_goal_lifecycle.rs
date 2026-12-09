use assert_cmd::Command;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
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

fn setup_repo_with_fake_gh() -> (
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
    git(&work, &["config", "user.name", "Lifecycle Bot"]);
    git(&work, &["config", "user.email", "bot@example.com"]);
    git(&work, &["checkout", "-b", "main"]);
    std::fs::write(work.join("app.txt"), "v0\n").unwrap();
    git(&work, &["add", "app.txt"]);
    git(&work, &["commit", "-m", "initial commit"]);
    git(&work, &["push", "-u", "origin", "main"]);

    let fake_gh = tmp.path().join("fake-gh");
    let script = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if echo "$*" | grep -q "mergeable"; then
    HEAD_OID=$(git for-each-ref --format='%(objectname)' 'refs/heads/zzzops/pr/*' | head -n1)
    echo "{\"mergeable\":\"MERGEABLE\",\"mergeStateStatus\":\"CLEAN\",\"headRefOid\":\"$HEAD_OID\",\"statusCheckRollup\":[]}"
    exit 0
  fi
  exit 1
fi
if [ "$1" = "pr" ] && [ "$2" = "create" ]; then
  echo '{"number": 77, "url": "https://github.com/example/repo/pull/77"}'
  exit 0
fi
if [ "$1" = "pr" ] && [ "$2" = "merge" ]; then
  exit 0
fi
exit 0
"#;
    std::fs::write(&fake_gh, script).unwrap();
    std::fs::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let trace = tmp.path().join("trace.jsonl");
    (tmp, work, fake_gh, trace)
}

fn zrun(work: &Path, fake_gh: &Path, trace: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(work)
        .env("ZZZOPS_GH_BIN", fake_gh)
        .env("ZZZOPS_TRACE", trace)
        .env("ZZZOPS_NOW", "1760000100")
        .args(args)
        .output()
        .unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).expect("valid json output");
    (rc, val)
}

#[test]
fn full_goal_lifecycle_from_new_through_review_filter_integrate_and_merge() {
    let (tmp, work, fake_gh, trace) = setup_repo_with_fake_gh();

    let (rc, _) = zrun(&work, &fake_gh, &trace, &["bootstrap", "--commit"]);
    assert_eq!(rc, 0);
    // Add a verification command so checks.run exercises real execution + test_cost.
    let mut pol: Value =
        serde_json::from_str(&std::fs::read_to_string(work.join(".zzzops/POLICY.json")).unwrap())
            .unwrap();
    pol["settings"]["verification"]["commands"] = json!(["test -f app.txt"]);
    std::fs::write(
        work.join(".zzzops/POLICY.json"),
        serde_json::to_string_pretty(&pol).unwrap(),
    )
    .unwrap();
    git(&work, &["add", ".zzzops/POLICY.json"]);
    git(&work, &["commit", "-m", "enable test command"]);
    git(&work, &["push", "origin", "main"]);

    // 1. Create goal idempotently.
    let goal_file = tmp.path().join("goal.json");
    std::fs::write(
        &goal_file,
        json!({
            "title": "Add greeting feature",
            "spec": "Update app.txt with greeting and tests.",
            "request_key": "req-greet-1"
        })
        .to_string(),
    )
    .unwrap();
    let (rc, created) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["new", "--file", goal_file.to_str().unwrap()],
    );
    assert_eq!(rc, 0, "new failed: {created}");
    assert_eq!(created["goal"], 1);
    assert_eq!(created["created"]["recovered"], false);

    let (rc_dup, dup) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["new", "--file", goal_file.to_str().unwrap()],
    );
    assert_eq!(rc_dup, 0);
    assert_eq!(dup["created"]["recovered"], true);

    // 2. Design attempt 1.
    let (rc, card) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "design", "--as", "claude:d1"],
    );
    assert_eq!(rc, 0, "start design failed: {card}");
    assert_eq!(card["node"], "design");
    let art = tmp.path().join("design.md");
    std::fs::write(&art, "# Design\nWrite greeting.\n").unwrap();
    let out_f = tmp.path().join("out.json");
    std::fs::write(&out_f, json!({"summary": "Initial design"}).to_string()).unwrap();
    let (rc, sub) = zrun(
        &work,
        &fake_gh,
        &trace,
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
            art.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0, "submit design failed: {sub}");

    // 3. Review design raises 1 material finding and 1 non-material note; adversary approves.
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "review_design", "--as", "claude:r1"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({
            "decision": "changes_requested",
            "summary": "Needs error bound",
            "scaffold_needed": false,
            "findings": [
                {"lens": "intent", "text": "Clarify newline contract", "impact": "ambiguous format", "material": true},
                {"lens": "truth", "text": "Mention UTF-8 explicitly", "impact": "docs clarity", "material": false}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let (rc, rsub) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "review_design",
            "--attempt",
            "1",
            "--as",
            "claude:r1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0, "review_design failed: {rsub}");

    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "adversary_design", "--as", "claude:a1"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({"decision": "approved", "summary": "No adversary risks", "findings": []})
            .to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "adversary_design",
            "--attempt",
            "1",
            "--as",
            "claude:a1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    // 4. Filter design promotes the non-material note to `keep`.
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "filter_design", "--as", "claude:f1"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({
            "summary": "2 findings kept",
            "verdicts": {"review_design:1:2": {"verdict": "keep", "reason": "encoding matters"}}
        })
        .to_string(),
    )
    .unwrap();
    let (rc, fsub) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "filter_design",
            "--attempt",
            "1",
            "--as",
            "claude:f1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0, "filter_design failed: {fsub}");

    // 5. Design reopened -> answers both live findings with `fixed:`.
    let (rc, card2) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "design", "--as", "claude:d2"],
    );
    assert_eq!(rc, 0, "reopened design start failed: {card2}");
    assert_eq!(card2["reason"], "reopened");
    assert_eq!(card2["corrections"].as_array().unwrap().len(), 2);

    std::fs::write(&art, "# Design v2\nUTF-8 with trailing newline.\n").unwrap();
    std::fs::write(
        &out_f,
        json!({
            "summary": "Clarified UTF-8 and newline",
            "responses": {
                "review_design:1:1": "fixed: specified trailing newline",
                "review_design:1:2": "fixed: documented UTF-8 encoding"
            }
        })
        .to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "design",
            "--attempt",
            "2",
            "--as",
            "claude:d2",
            "--output",
            out_f.to_str().unwrap(),
            "--artifact",
            art.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    // 6. Re-review approves and resolves prior findings; adversary + filter approve.
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "review_design", "--as", "claude:r2"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({
            "decision": "approved",
            "summary": "Design clean",
            "scaffold_needed": false,
            "findings": [
                {"id": "review_design:1:1", "status": "resolved"},
                {"id": "review_design:1:2", "status": "resolved"}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "review_design",
            "--attempt",
            "2",
            "--as",
            "claude:r2",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "adversary_design", "--as", "claude:a2"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({"decision": "approved", "summary": "Ok", "findings": []}).to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "adversary_design",
            "--attempt",
            "2",
            "--as",
            "claude:a2",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "filter_design", "--as", "claude:f2"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({"summary": "Clean", "verdicts": {}}).to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "filter_design",
            "--attempt",
            "2",
            "--as",
            "claude:f2",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    // 7. Human approves design via fenced `answer`.
    let (rc, nxt) = zrun(&work, &fake_gh, &trace, &["next", "--goal", "1", "--all"]);
    assert_eq!(rc, 0);
    let fp = nxt["needs_human"][0]["fp"].as_str().unwrap().to_string();
    let ans_f = tmp.path().join("ans.json");
    std::fs::write(
        &ans_f,
        json!({"decision": "approved", "quote": "ship it", "decided_by": "owner"}).to_string(),
    )
    .unwrap();
    let (rc, ares) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "answer",
            "1",
            "approve_design",
            "--fp",
            &fp,
            "--file",
            ans_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0, "answer approve_design failed: {ares}");

    // 8. Run `base` op -> creates isolated worktree `.zzzops/worktrees/g1`.
    let (rc, base_res) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "base", "--as", "op:b1"],
    );
    assert_eq!(rc, 0, "base op failed: {base_res}");
    assert_eq!(base_res["op_ok"], true);

    // 9. `test_design` commits test in worktree & submits.
    let (rc, td_card) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "test_design", "--as", "claude:t1"],
    );
    assert_eq!(rc, 0, "test_design start failed: {td_card}");
    let wt = Path::new(td_card["worktree"].as_str().unwrap());
    std::fs::write(wt.join("test_app.sh"), "#!/bin/sh\ngrep -q hello app.txt\n").unwrap();
    git(wt, &["add", "test_app.sh"]);
    git(wt, &["commit", "-m", "test: verify greeting"]);
    std::fs::write(&out_f, json!({"summary": "Add greeting test", "commands": ["sh test_app.sh"], "cost": {"estimated_ms": 10}}).to_string()).unwrap();
    let (rc, td_sub) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "test_design",
            "--attempt",
            "1",
            "--as",
            "claude:t1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0, "test_design submit failed: {td_sub}");

    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "review_tests", "--as", "claude:rt1"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({"decision": "approved", "summary": "Tests match design", "findings": []})
            .to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "review_tests",
            "--attempt",
            "1",
            "--as",
            "claude:rt1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    // 10. `implement` commits implementation & review artifact in worktree.
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "implement", "--as", "claude:i1"],
    );
    assert_eq!(rc, 0);
    std::fs::write(wt.join("app.txt"), "hello world\n").unwrap();
    std::fs::create_dir_all(wt.join(".zzzops/reviews/g1")).unwrap();
    std::fs::write(
        wt.join(".zzzops/reviews/g1/notes.md"),
        "internal review note\n",
    )
    .unwrap();
    git(wt, &["add", "app.txt", ".zzzops/reviews/g1/notes.md"]);
    git(wt, &["commit", "-m", "feat: print hello world"]);
    std::fs::write(
        &out_f,
        json!({"summary": "Implemented greeting"}).to_string(),
    )
    .unwrap();
    let (rc, isub) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "implement",
            "--attempt",
            "1",
            "--as",
            "claude:i1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0, "implement submit failed: {isub}");

    // 11. `run_tests` op runs policy check and records test_cost.
    let (rc, rt_res) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "run_tests", "--as", "op:chk1"],
    );
    assert_eq!(rc, 0, "run_tests failed: {rt_res}");
    assert_eq!(rt_res["op_ok"], true);
    assert!(rt_res["output"]["result"]["test_cost"]["total_ms"]
        .as_u64()
        .is_some());

    // 12. `review_impl` and `filter_impl` approve.
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "review_impl", "--as", "claude:ri1"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({"decision": "approved", "summary": "LGTM", "findings": []}).to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "review_impl",
            "--attempt",
            "1",
            "--as",
            "claude:ri1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "filter_impl", "--as", "claude:fi1"],
    );
    assert_eq!(rc, 0);
    std::fs::write(
        &out_f,
        json!({"summary": "No findings", "verdicts": {}}).to_string(),
    )
    .unwrap();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "submit",
            "1",
            "filter_impl",
            "--attempt",
            "1",
            "--as",
            "claude:fi1",
            "--output",
            out_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    // 13. `integrate` creates review-free PR branch via fake gh & `approve_merge` answers.
    let (rc, int_res) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "integrate", "--as", "op:int1"],
    );
    assert_eq!(rc, 0, "integrate failed: {int_res}");
    assert_eq!(int_res["output"]["pr"]["number"], 77);
    let pr_head = int_res["output"]["pr"]["head_sha"].as_str().unwrap();
    let pr_files = git(&work, &["ls-tree", "-r", "--name-only", pr_head]);
    assert!(
        !pr_files.contains(".zzzops/reviews/g1/notes.md"),
        "PR leaked review notes: {pr_files}"
    );

    let (rc, nxt_m) = zrun(&work, &fake_gh, &trace, &["next", "--goal", "1", "--all"]);
    assert_eq!(rc, 0);
    let mfp = nxt_m["needs_human"][0]["fp"].as_str().unwrap().to_string();
    let (rc, _) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "answer",
            "1",
            "approve_merge",
            "--fp",
            &mfp,
            "--file",
            ans_f.to_str().unwrap(),
        ],
    );
    assert_eq!(rc, 0);

    // 14. `merge` op finishes and closes goal cleanly.
    let (rc, merge_res) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["start", "1", "merge", "--as", "op:m1"],
    );
    assert_eq!(rc, 0, "merge failed: {merge_res}");
    assert_eq!(merge_res["op_ok"], true);

    let (rc, shown) = zrun(&work, &fake_gh, &trace, &["show", "1", "--json"]);
    assert_eq!(rc, 0);
    assert_eq!(shown["document"]["state"], "closed");
    assert!(trace.exists(), "ZZZOPS_TRACE file should exist");
}

fn bootstrap_with_alt_graph(work: &Path, fake_gh: &Path, trace: &Path) {
    let (rc, _) = zrun(work, fake_gh, trace, &["bootstrap", "--commit"]);
    assert_eq!(rc, 0);
    let path = work.join(".zzzops/workflow.json");
    let mut wf: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let default = wf["graphs"]["default"].clone();
    wf["graphs"]["alt"] = default;
    std::fs::write(&path, serde_json::to_string_pretty(&wf).unwrap()).unwrap();
    git(work, &["add", ".zzzops/workflow.json"]);
    git(work, &["commit", "-m", "add alt graph"]);
    git(work, &["push", "origin", "main"]);
}

fn new_goal(tmp: &Path, work: &Path, fake_gh: &Path, trace: &Path, extra: Value) -> (i32, Value) {
    let mut spec = json!({"title": "Graph pick", "spec": "Pick a graph."});
    for (k, v) in extra.as_object().unwrap() {
        spec[k] = v.clone();
    }
    let file = tmp.join("goal-graph.json");
    std::fs::write(&file, spec.to_string()).unwrap();
    zrun(
        work,
        fake_gh,
        trace,
        &["new", "--file", file.to_str().unwrap()],
    )
}

#[test]
fn new_goal_with_graph_alt_records_graph() {
    let (tmp, work, fake_gh, trace) = setup_repo_with_fake_gh();
    bootstrap_with_alt_graph(&work, &fake_gh, &trace);
    let (rc, created) = new_goal(tmp.path(), &work, &fake_gh, &trace, json!({"graph": "alt"}));
    assert_eq!(rc, 0, "new failed: {created}");
    let gid = created["goal"].as_u64().unwrap();
    let (rc, shown) = zrun(
        &work,
        &fake_gh,
        &trace,
        &["show", &gid.to_string(), "--json"],
    );
    assert_eq!(rc, 0);
    assert_eq!(shown["document"]["graph"], "alt");
    let (rc, plain) = new_goal(
        tmp.path(),
        &work,
        &fake_gh,
        &trace,
        json!({"title": "Plain"}),
    );
    assert_eq!(rc, 0, "{plain}");
    let (_, shown) = zrun(
        &work,
        &fake_gh,
        &trace,
        &[
            "show",
            &plain["goal"].as_u64().unwrap().to_string(),
            "--json",
        ],
    );
    assert_eq!(shown["document"]["graph"], "default");
}

#[test]
fn new_goal_with_unknown_graph_is_refused() {
    let (tmp, work, fake_gh, trace) = setup_repo_with_fake_gh();
    bootstrap_with_alt_graph(&work, &fake_gh, &trace);
    let (rc, out) = new_goal(
        tmp.path(),
        &work,
        &fake_gh,
        &trace,
        json!({"graph": "nope"}),
    );
    assert_ne!(rc, 0);
    assert!(out.to_string().contains("unknown graph 'nope'"), "{out}");
    let (rc, out) = new_goal(
        tmp.path(),
        &work,
        &fake_gh,
        &trace,
        json!({"graph": "bad\nname"}),
    );
    assert_ne!(rc, 0, "{out}");
}
