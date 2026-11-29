use std::fs;

use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;

#[test]
fn status_reports_json_shadowing_and_home_local_mcp_hint() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let claude_home = home.join(".claude");
    let claude_json = home.join(".claude.json");
    let agy_global = home.join(".gemini/config");
    let agy_cli = home.join(".gemini/antigravity-cli");
    let state_dir = home.join("state");

    fs::create_dir_all(claude_home.join("skills/my-skill")).unwrap();
    fs::write(
        claude_home.join("skills/my-skill/SKILL.md"),
        "---\nname: my-skill\ndescription: Mine\n---\nHi\n",
    )
    .unwrap();

    // CLI-only skill shadowing `my-skill`
    fs::create_dir_all(agy_cli.join("skills/my-skill")).unwrap();
    fs::write(
        agy_cli.join("skills/my-skill/SKILL.md"),
        "---\nname: my-skill\ndescription: CLI override\n---\nShadow\n",
    )
    .unwrap();

    // Empty top-level mcpServers, but home project has a local MCP server
    let actual_home = dirs::home_dir().unwrap();
    fs::write(
        &claude_json,
        serde_json::to_string_pretty(&json!({
            "mcpServers": {},
            "projects": {
                actual_home.to_string_lossy().to_string(): {
                    "mcpServers": {
                        "home-server": { "type": "http", "url": "https://home.example.com/mcp" }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let output = assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "status",
            "--json",
            "--claude-home",
            claude_home.to_str().unwrap(),
            "--claude-json",
            claude_json.to_str().unwrap(),
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--agy-cli-dir",
            agy_cli.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["scopes"][0]["scope"], "global");
    assert_eq!(report["scopes"][0]["skills"][0]["name"], "my-skill");
    assert_eq!(report["scopes"][0]["skills"][0]["state"], "unsynced");
    assert_eq!(
        report["scopes"][0]["shadowed_cli_skills"][0]["skill_name"],
        "my-skill"
    );
    let hints = report["scopes"][0]["hints"].as_array().unwrap();
    assert!(hints
        .iter()
        .any(|h| h.as_str().unwrap().contains("--include-local-mcp")));
}

#[test]
fn doctor_exits_zero_when_clean_and_nonzero_on_errors() {
    let tmp = TempDir::new().unwrap();
    let claude_home = tmp.path().join(".claude");
    let claude_json = tmp.path().join(".claude.json");
    let agy_global = tmp.path().join(".gemini/config");
    let state_dir = tmp.path().join("state");

    fs::create_dir_all(claude_home.join("skills/good-skill")).unwrap();
    fs::write(
        claude_home.join("skills/good-skill/SKILL.md"),
        "---\nname: good-skill\ndescription: Valid skill\n---\nSteps\n",
    )
    .unwrap();
    fs::write(&claude_json, r#"{"mcpServers": {}}"#).unwrap();

    // Clean run -> exit 0
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "doctor",
            "--claude-home",
            claude_home.to_str().unwrap(),
            "--claude-json",
            claude_json.to_str().unwrap(),
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("All checks passed"));

    // Introduce invalid agent frontmatter -> exit non-zero
    fs::create_dir_all(claude_home.join("agents")).unwrap();
    fs::write(
        claude_home.join("agents/broken.md"),
        "---\nname: -bad-name\ndescription: Invalid leading dash\n---\nPrompt\n",
    )
    .unwrap();

    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "doctor",
            "--claude-home",
            claude_home.to_str().unwrap(),
            "--claude-json",
            claude_json.to_str().unwrap(),
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stdout(predicate::str::contains("[ERROR]"))
        .stdout(predicate::str::contains("must not start with '-'"));

    // With --warn-only -> exit 0 even when errors exist
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "doctor",
            "--warn-only",
            "--claude-home",
            claude_home.to_str().unwrap(),
            "--claude-json",
            claude_json.to_str().unwrap(),
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .assert()
        .success();
}
