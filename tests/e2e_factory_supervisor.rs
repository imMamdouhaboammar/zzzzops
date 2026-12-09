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
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  if echo "$*" | grep -q "mergeable"; then
    HEAD_OID=$(git for-each-ref --format='%(objectname)' 'refs/heads/zzzops/pr/*' | head -n1)
    echo "{\"mergeable\":\"MERGEABLE\",\"mergeStateStatus\":\"CLEAN\",\"headRefOid\":\"$HEAD_OID\",\"statusCheckRollup\":[]}"
    exit 0
  fi
  exit 1
fi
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
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            saved.push(((*k).to_string(), std::env::var(k).ok()));
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in self.saved.iter().rev() {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}

#[test]
fn verification_command_does_not_see_secrets() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env = EnvGuard::set(&[
        ("ZZZOPS_SANDBOX_USER", None),
        ("NVIDIA_API_KEY", Some("sk-test")),
        ("GITHUB_TOKEN", Some("ghs-secret-token")),
        ("GH_TOKEN", Some("gh-secret-token")),
        ("ZZZOPS_APP_TOKEN", Some("app-secret-token")),
        ("ACTIONS_RUNTIME_TOKEN", Some("actions-rt-secret")),
        ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", Some("actions-id-secret")),
        (
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            Some("https://actions.invalid/id"),
        ),
        ("ACTIONS_CACHE_URL", Some("https://actions.invalid/cache")),
        (
            "ACTIONS_RESULTS_URL",
            Some("https://actions.invalid/results"),
        ),
        ("INPUT_SECRET_KEY", Some("input-secret-val")),
    ]);

    for expected in [
        "NVIDIA_API_KEY",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "ZZZOPS_APP_TOKEN",
        "ACTIONS_RUNTIME_TOKEN",
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
        "ACTIONS_ID_TOKEN_REQUEST_URL",
        "ACTIONS_CACHE_URL",
        "ACTIONS_RESULTS_URL",
    ] {
        assert!(
            zzzzops::exec::SCRUBBED_ENV.contains(&expected),
            "SCRUBBED_ENV missing {expected}"
        );
    }

    let tmp = TempDir::new().unwrap();
    let opts = zzzzops::exec::BoundedExecOpts {
        cwd: tmp.path().to_path_buf(),
        timeout_ms: 5_000,
        ..Default::default()
    };
    let res = zzzzops::exec::run_bounded_shell("env > out.txt", &opts).unwrap();
    assert_eq!(
        res.exit_code,
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let dump = std::fs::read_to_string(tmp.path().join("out.txt")).unwrap();
    for forbidden in [
        "sk-test",
        "NVIDIA_API_KEY=",
        "GITHUB_TOKEN=",
        "GH_TOKEN=",
        "ZZZOPS_APP_TOKEN=",
        "ACTIONS_RUNTIME_TOKEN=",
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN=",
        "ACTIONS_ID_TOKEN_REQUEST_URL=",
        "ACTIONS_CACHE_URL=",
        "ACTIONS_RESULTS_URL=",
        "INPUT_",
    ] {
        assert!(
            !dump.contains(forbidden),
            "verification command leaked {forbidden:?} in env dump:\n{dump}"
        );
    }
}

#[test]
fn sandbox_user_wraps_with_sudo() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let argv_file = tmp.path().join("sudo_argv.txt");
    let env_file = tmp.path().join("sudo_env.txt");
    let fake_sudo = bin_dir.join("sudo");
    std::fs::write(
        &fake_sudo,
        format!(
            "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"{}\"\nenv > \"{}\"\nexit 0\n",
            argv_file.display(),
            env_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_sudo, std::fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{orig_path}", bin_dir.display());
    let _env = EnvGuard::set(&[
        ("PATH", Some(&new_path)),
        ("ZZZOPS_SANDBOX_USER", Some("sbx")),
        ("NVIDIA_API_KEY", Some("sk-must-not-leak")),
        ("GITHUB_TOKEN", Some("gh-must-not-leak")),
        ("ZZZOPS_APP_TOKEN", Some("app-must-not-leak")),
        ("INPUT_TOKEN", Some("input-must-not-leak")),
        ("ACTIONS_RUNTIME_TOKEN", Some("act-must-not-leak")),
        ("NVIDIA_BASE_URL", Some("http://127.0.0.1:4321")),
        ("NVIDIA_PARALLEL_MAX_TOKENS", Some("16384")),
        ("ZZZOPS_GOAL", Some("42")),
    ]);

    let opts = zzzzops::exec::BoundedExecOpts {
        cwd: tmp.path().to_path_buf(),
        env: vec![
            ("ZZZOPS_NODE".into(), "implement".into()),
            ("NVIDIA_API_KEY".into(), "sk-opts-leak".into()),
        ],
        timeout_ms: 5_000,
        ..Default::default()
    };
    let res = zzzzops::exec::run_bounded_command("echo", &["hello"], &opts).unwrap();
    assert_eq!(
        res.exit_code,
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let argv_raw = std::fs::read_to_string(&argv_file).expect("fake sudo recorded argv");
    let argv: Vec<&str> = argv_raw.lines().collect();
    assert!(argv.len() >= 8, "expected sudo wrapper argv, got: {argv:?}");
    assert_eq!(&argv[..5], &["-n", "-u", "sbx", "env", "-i"]);
    assert!(
        argv.iter().any(|a| a.starts_with("PATH=")),
        "missing PATH in {argv:?}"
    );
    assert!(
        argv.contains(&"HOME=/home/sbx"),
        "missing HOME=/home/sbx in {argv:?}"
    );
    assert!(
        argv.contains(&"LANG=C.UTF-8"),
        "missing LANG=C.UTF-8 in {argv:?}"
    );
    assert!(
        argv.contains(&"NVIDIA_BASE_URL=http://127.0.0.1:4321"),
        "missing NVIDIA_BASE_URL in {argv:?}"
    );
    assert!(
        argv.contains(&"NVIDIA_PARALLEL_MAX_TOKENS=16384"),
        "missing NVIDIA_PARALLEL_MAX_TOKENS in {argv:?}"
    );
    assert!(
        argv.contains(&"ZZZOPS_GOAL=42"),
        "missing ZZZOPS_GOAL in {argv:?}"
    );
    assert!(
        argv.contains(&"ZZZOPS_NODE=implement"),
        "missing ZZZOPS_NODE in {argv:?}"
    );
    assert!(
        !argv_raw.contains("ZZZOPS_SANDBOX_USER="),
        "sandbox argv must not forward ZZZOPS_SANDBOX_USER:\n{argv_raw}"
    );
    assert_eq!(&argv[argv.len() - 2..], &["echo", "hello"]);

    let sudo_env_raw = std::fs::read_to_string(&env_file).expect("fake sudo recorded env");
    for forbidden in [
        "NVIDIA_API_KEY",
        "GITHUB_TOKEN",
        "ZZZOPS_APP_TOKEN",
        "INPUT_TOKEN",
        "ACTIONS_RUNTIME_TOKEN",
        "sk-must-not-leak",
        "sk-opts-leak",
    ] {
        assert!(
            !argv_raw.contains(forbidden),
            "sandbox argv leaked {forbidden:?}:\n{argv_raw}"
        );
        assert!(
            !sudo_env_raw.contains(forbidden),
            "sudo process env leaked {forbidden:?}:\n{sudo_env_raw}"
        );
    }

    // Verify run_bounded_shell under ZZZOPS_SANDBOX_USER uses `sh -c` (not `sh -lc`)
    // and preserves the PATH passed via `env -i`.
    let shell_res = zzzzops::exec::run_bounded_shell("echo shell-ok", &opts).unwrap();
    assert_eq!(
        shell_res.exit_code,
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&shell_res.stderr)
    );
    let shell_argv_raw =
        std::fs::read_to_string(&argv_file).expect("fake sudo recorded shell argv");
    let shell_argv: Vec<&str> = shell_argv_raw.lines().collect();
    let expected_path_arg = format!("PATH={new_path}");
    assert_eq!(&shell_argv[..5], &["-n", "-u", "sbx", "env", "-i"]);
    assert!(
        shell_argv.contains(&expected_path_arg.as_str()),
        "shell sandbox argv did not preserve PATH={new_path}: {shell_argv:?}"
    );
    assert!(
        !shell_argv_raw.contains("ZZZOPS_SANDBOX_USER="),
        "shell sandbox argv must not forward ZZZOPS_SANDBOX_USER:\n{shell_argv_raw}"
    );
    assert!(
        !shell_argv.contains(&"-lc"),
        "shell sandbox argv must not use login shell -lc: {shell_argv:?}"
    );
    assert_eq!(
        &shell_argv[shell_argv.len() - 3..],
        &["sh", "-c", "echo shell-ok"]
    );
}

#[test]
fn default_model_is_nemotron_super() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env = EnvGuard::set(&[
        ("ZZZOPS_SANDBOX_USER", None),
        ("NVIDIA_PARALLEL_MODEL", None),
        ("ZZZOPS_ADAPTER_CMD", None),
        ("NVIDIA_API_KEY", Some("sk-adapter-secret")),
    ]);

    assert_eq!(
        zzzzops::factory::agents::DEFAULT_NVIDIA_PARALLEL_MODEL,
        "nvidia/nemotron-3.5-super-vl-120b-a12b"
    );
    assert_eq!(
        zzzzops::factory::agents::ULTRA_NVIDIA_PARALLEL_MODEL,
        "nvidia/nemotron-3-ultra-550b-a55b"
    );

    let tmp = TempDir::new().unwrap();
    let probe = tmp.path().join("probe.sh");
    std::fs::write(
        &probe,
        r#"#!/bin/sh
printf '{"model":"%s","api_key":"%s"}' "$NVIDIA_PARALLEL_MODEL" "$NVIDIA_API_KEY" > "$ZZZOPS_OUT_FILE"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut adapter = zzzzops::factory::agents::builtin_adapters()
        .remove("script")
        .unwrap();
    adapter.program = probe.to_string_lossy().into_owned();
    adapter.args.clear();

    let impl_card = json!({
        "goal": 1,
        "node": "implement",
        "attempt": 1,
        "holder": "worker-1",
        "capability": "implementation",
        "prompt": "do work"
    });
    let impl_res = zzzzops::factory::agents::execute_adapter(
        &adapter,
        tmp.path(),
        &impl_card,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .unwrap();
    let impl_out = impl_res.output_json.expect("impl output json");
    assert_eq!(impl_out["model"], "nvidia/nemotron-3.5-super-vl-120b-a12b");
    assert_eq!(impl_out["api_key"], "");

    for cap in ["architectural", "reasoning"] {
        let cap_card = json!({
            "goal": 1,
            "node": "design",
            "attempt": 1,
            "holder": "worker-1",
            "capability": cap,
            "prompt": "think deeply"
        });
        let cap_res = zzzzops::factory::agents::execute_adapter(
            &adapter,
            tmp.path(),
            &cap_card,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .unwrap();
        let cap_out = cap_res.output_json.expect("capability output json");
        assert_eq!(
            cap_out["model"], "nvidia/nemotron-3-ultra-550b-a55b",
            "capability={cap}"
        );
    }
}

#[test]
fn sandbox_dirty_worktree_commits_before_submit() {
    let (tmp, work, fake_gh, _worker_script) = setup_factory_repo();
    assert_eq!(
        zrun(
            &work,
            &fake_gh,
            Path::new("/bin/true"),
            &["bootstrap", "--commit"]
        )
        .0,
        0
    );
    git(&work, &["push", "origin", "main"]);

    let gf = tmp.path().join("goal_sandbox.json");
    std::fs::write(
        &gf,
        serde_json::to_vec(&json!({
            "title": "Sandbox dirty worktree commit",
            "spec": "Verify orchestrator commits dirty worktree changes under ZZZOPS_SANDBOX_USER",
            "skip": [
                "approve_design",
                "design",
                "review_design",
                "adversary_design",
                "filter_design",
                "test_design",
                "review_tests"
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let (rc_new, new_out) = zrun(
        &work,
        &fake_gh,
        Path::new("/bin/true"),
        &["new", "--file", gf.to_str().unwrap()],
    );
    assert_eq!(rc_new, 0, "new failed: {new_out}");
    let gid = new_out["goal"].as_u64().unwrap();

    // Fake sudo that strips `-n -u <user>` and executes `env -i ... <cmd>`.
    let bin_dir = tmp.path().join("sandbox-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fake_sudo = bin_dir.join("sudo");
    std::fs::write(&fake_sudo, "#!/bin/sh\nshift 3\nexec \"$@\"\n").unwrap();
    std::fs::set_permissions(&fake_sudo, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Worker writes to worktree WITHOUT running git add/commit.
    let sandbox_worker = tmp.path().join("sandbox_worker.sh");
    std::fs::write(
        &sandbox_worker,
        r#"#!/bin/sh
set -e
printf 'hello sandbox\n' > app.txt
printf '{"summary":"Implemented in sandbox"}' > "$ZZZOPS_OUT_FILE"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&sandbox_worker, std::fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{orig_path}", bin_dir.display());
    // Tick 1 runs `base`, Tick 2 runs `implement` under ZZZOPS_SANDBOX_USER.
    let mut tick_val = json!({});
    for _ in 0..2 {
        let tick_out = Command::cargo_bin("zzzzops")
            .unwrap()
            .current_dir(&work)
            .env("PATH", &new_path)
            .env("ZZZOPS_SANDBOX_USER", "sbx")
            .env("ZZZOPS_GH_BIN", &fake_gh)
            .env("ZZZOPS_NOW", "1760003010")
            .env("ZZZOPS_BUILTIN_SCANNERS_ONLY", "1")
            .env("ZZZOPS_ADAPTER_CMD", &sandbox_worker)
            .args(["factory", "tick", "--adapter", "script", "--json"])
            .output()
            .unwrap();
        assert!(
            tick_out.status.success(),
            "tick failed: stdout={} stderr={}",
            String::from_utf8_lossy(&tick_out.stdout),
            String::from_utf8_lossy(&tick_out.stderr)
        );
        tick_val = serde_json::from_slice(&tick_out.stdout).expect("tick json");
        assert_eq!(tick_val["ok"], true, "tick: {tick_val}");
        assert_eq!(tick_val["succeeded"], 1, "tick: {tick_val}");
    }

    let (rc_show, show_out) = zrun(
        &work,
        &fake_gh,
        Path::new("/bin/true"),
        &["show", &gid.to_string(), "--json"],
    );
    assert_eq!(rc_show, 0, "show failed: {show_out}");
    let commit = show_out["document"]["records"]["implement"]["output"]["code"]["commit"]
        .as_str()
        .unwrap_or_else(|| {
            panic!("missing implement.output.code.commit; tick={tick_val} show={show_out}")
        });
    assert_eq!(commit.len(), 40, "expected 40-char sha, got {commit}");
    assert_eq!(
        git(&work, &["show", &format!("{commit}:app.txt")]),
        "hello sandbox"
    );
}
