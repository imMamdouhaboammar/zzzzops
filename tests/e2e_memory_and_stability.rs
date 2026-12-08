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

fn setup_repo() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-b", "main"]);
    git(&work, &["config", "user.name", "Stability Bot"]);
    git(&work, &["config", "user.email", "stab@example.com"]);
    std::fs::write(work.join("README.md"), "# test\n").unwrap();
    git(&work, &["add", "README.md"]);
    git(&work, &["commit", "-m", "init"]);
    (tmp, work)
}

fn zrun(work: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .current_dir(work)
        .env("ZZZOPS_NOW", "1760002000")
        .args(args)
        .output()
        .unwrap();
    let rc = out.status.code().unwrap_or(-1);
    let val: Value = serde_json::from_slice(&out.stdout).expect("valid json");
    (rc, val)
}

#[test]
fn memory_injection_independence_crash_loop_and_doctor() {
    let (tmp, work) = setup_repo();
    assert_eq!(zrun(&work, &["bootstrap", "--commit"]).0, 0);

    // 1. Memory add (with dedup), search, export, import.
    let (rc_m1, m1) = zrun(
        &work,
        &[
            "memory",
            "add",
            "--kind",
            "lesson",
            "--title",
            "Validate greeting newline",
            "--body",
            "Ensure greeting feature ends with a trailing newline.",
            "--tag",
            "greeting",
            "--path",
            "src/greeting.rs",
        ],
    );
    assert_eq!(rc_m1, 0);
    assert_eq!(m1["deduplicated"], false);

    let (rc_m2, m2) = zrun(
        &work,
        &[
            "memory",
            "add",
            "--kind",
            "lesson",
            "--title",
            "Validate greeting newline",
            "--body",
            "Ensure greeting feature ends with a trailing newline.",
        ],
    );
    assert_eq!(rc_m2, 0);
    assert_eq!(m2["deduplicated"], true);

    let (rc_ms, ms) = zrun(&work, &["memory", "search", "greeting newline"]);
    assert_eq!(rc_ms, 0);
    assert_eq!(ms["count"], 1);

    let exp_file = tmp.path().join("mem.jsonl");
    assert_eq!(
        zrun(&work, &["memory", "export", exp_file.to_str().unwrap()]).0,
        0
    );
    assert_eq!(
        zrun(&work, &["memory", "import", exp_file.to_str().unwrap()]).0,
        0
    );

    // 2. Create goal -> start design -> verify memory injected into card & <= 4096 bytes.
    let gf = tmp.path().join("goal.json");
    std::fs::write(
        &gf,
        json!({"title": "Greeting feature", "spec": "Implement greeting newline behavior"})
            .to_string(),
    )
    .unwrap();
    assert_eq!(zrun(&work, &["new", "--file", gf.to_str().unwrap()]).0, 0);

    let (rc_d1, card) = zrun(&work, &["start", "1", "design", "--as", "claude:author1"]);
    assert_eq!(rc_d1, 0);
    assert!(card.to_string().len() <= 4096);
    assert_eq!(card["memories"][0]["title"], "Validate greeting newline");

    let art = tmp.path().join("design.md");
    std::fs::write(&art, "# Design\n").unwrap();
    let out_f = tmp.path().join("out.json");
    std::fs::write(&out_f, json!({"summary": "Done"}).to_string()).unwrap();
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
                "claude:author1",
                "--output",
                out_f.to_str().unwrap(),
                "--artifact",
                art.to_str().unwrap()
            ]
        )
        .0,
        0
    );

    // 3. Same holder attempting review_design is refused with `independence`.
    let (rc_ind, err_ind) = zrun(
        &work,
        &["start", "1", "review_design", "--as", "claude:author1"],
    );
    assert_eq!(rc_ind, 1);
    assert_eq!(err_ind["error"]["code"], "independence");

    // 4. CrashLoop after 3 consecutive abandons, reset cleanly by reopen.
    for att in 1..=3 {
        let (rc_s, _) = zrun(
            &work,
            &[
                "start",
                "1",
                "review_design",
                "--as",
                "claude:rev1",
                "--reclaim",
            ],
        );
        // First claim doesn't use --reclaim, subsequent ones do.
        if att == 1 {
            assert_eq!(rc_s, 1); // no existing lease to --reclaim
            assert_eq!(
                zrun(
                    &work,
                    &["start", "1", "review_design", "--as", "claude:rev1"]
                )
                .0,
                0
            );
        } else {
            assert_eq!(rc_s, 0);
        }
        assert_eq!(
            zrun(
                &work,
                &[
                    "abandon",
                    "1",
                    "review_design",
                    "--attempt",
                    &att.to_string(),
                    "--note",
                    "crashed"
                ]
            )
            .0,
            0
        );
    }

    let (rc_cl, err_cl) = zrun(
        &work,
        &[
            "start",
            "1",
            "review_design",
            "--as",
            "claude:rev2",
            "--reclaim",
        ],
    );
    assert_eq!(rc_cl, 1);
    assert_eq!(err_cl["error"]["code"], "crash_loop");

    // Doctor reports healthy scanners & active circuit breaker.
    let (rc_doc, doc) = zrun(&work, &["doctor"]);
    assert_eq!(rc_doc, 0);
    assert!(doc["scanners"]["secrets"]["builtin_available"]
        .as_bool()
        .unwrap());
    assert_eq!(doc["memory"]["entries"], 1);
    assert_eq!(
        doc["stability"]["circuit_breakers"]["g1:review_design"]["consecutive_failures"],
        3
    );

    // Reopen resets circuit breaker cleanly.
    let (rc_re, _) = zrun(
        &work,
        &["reopen", "1", "design", "--note", "reset circuit breaker"],
    );
    assert_eq!(rc_re, 0);
}
