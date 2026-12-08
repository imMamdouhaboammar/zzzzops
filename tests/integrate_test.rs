use assert_cmd::Command;
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;

#[test]
fn integrate_installs_is_idempotent_and_uninstalls_cleanly() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    // Seed existing configs for Antigravity, Claude, Codex, OpenCode
    let ag_dir = home.join(".gemini/antigravity");
    fs::create_dir_all(&ag_dir).unwrap();
    fs::write(
        ag_dir.join("mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "existing": { "command": "foo", "args": ["bar"] }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        home.join(".claude.json"),
        serde_json::to_string_pretty(&json!({
            "numStartups": 5,
            "mcpServers": { "other": { "command": "x", "args": [] } }
        }))
        .unwrap(),
    )
    .unwrap();

    let codex_dir = home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    fs::write(
        codex_dir.join("config.toml"),
        "model = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"other\"\nargs = []\n",
    )
    .unwrap();

    // 1. Dry run should not modify files
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .args([
            "integrate",
            "--home",
            home.to_str().unwrap(),
            "--binary",
            "/usr/local/bin/zzzzops",
            "--dry-run",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let dry_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["dry_run"], true);
    assert!(!home.join(".agents/skills/zzzzops/SKILL.md").exists());

    // 2. Real install
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .args([
            "integrate",
            "--home",
            home.to_str().unwrap(),
            "--binary",
            "/usr/local/bin/zzzzops",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let install_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(install_json["ok"], true);
    assert_eq!(install_json["skill"]["status"], "installed");

    // Verify Antigravity preserved existing + added zzzzops
    let ag: Value =
        serde_json::from_str(&fs::read_to_string(ag_dir.join("mcp_config.json")).unwrap()).unwrap();
    assert_eq!(ag["mcpServers"]["existing"]["command"], "foo");
    assert_eq!(
        ag["mcpServers"]["zzzzops"]["command"],
        "/usr/local/bin/zzzzops"
    );
    assert_eq!(ag["mcpServers"]["zzzzops"]["args"], json!(["mcp"]));

    // Verify Claude preserved numStartups & other
    let claude: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(claude["numStartups"], 5);
    assert_eq!(claude["mcpServers"]["other"]["command"], "x");
    assert_eq!(
        claude["mcpServers"]["zzzzops"]["command"],
        "/usr/local/bin/zzzzops"
    );

    // Verify Codex preserved existing + added [mcp_servers.zzzzops]
    let codex_toml = fs::read_to_string(codex_dir.join("config.toml")).unwrap();
    assert!(codex_toml.contains("model = \"gpt-5\""));
    assert!(codex_toml.contains("[mcp_servers.other]"));
    assert!(codex_toml.contains("[mcp_servers.zzzzops]"));
    assert!(codex_toml.contains("command = \"/usr/local/bin/zzzzops\""));

    // Verify Skill installed
    let skill_md = fs::read_to_string(home.join(".agents/skills/zzzzops/SKILL.md")).unwrap();
    assert!(skill_md.contains("name: zzzzops"));

    // 3. Idempotent re-run
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .args([
            "integrate",
            "--home",
            home.to_str().unwrap(),
            "--binary",
            "/usr/local/bin/zzzzops",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let rerun_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(rerun_json["skill"]["status"], "unchanged");

    // 4. Uninstall
    let out = Command::cargo_bin("zzzzops")
        .unwrap()
        .args(["integrate", "--home", home.to_str().unwrap(), "--uninstall"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let uninstall_json: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(uninstall_json["ok"], true);
    assert_eq!(uninstall_json["skill"]["status"], "removed");
    assert!(!home.join(".agents/skills/zzzzops/SKILL.md").exists());

    let ag_after: Value =
        serde_json::from_str(&fs::read_to_string(ag_dir.join("mcp_config.json")).unwrap()).unwrap();
    assert_eq!(ag_after["mcpServers"]["existing"]["command"], "foo");
    assert!(ag_after["mcpServers"].get("zzzzops").is_none());

    let codex_after = fs::read_to_string(codex_dir.join("config.toml")).unwrap();
    assert!(codex_after.contains("[mcp_servers.other]"));
    assert!(!codex_after.contains("[mcp_servers.zzzzops]"));
}
