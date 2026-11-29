use std::fs;

use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;

#[test]
fn transforms_agent_frontmatter_layout_and_tools_safely() {
    let tmp = TempDir::new().unwrap();
    let claude_home = tmp.path().join("claude");
    let agy_global = tmp.path().join("agy");
    let state_dir = tmp.path().join("state");

    fs::create_dir_all(claude_home.join("agents")).unwrap();
    fs::write(
        claude_home.join("agents/auditor.md"),
        r#"---
name: auditor
description: Security auditor
model: opus
permissionMode: plan
tools: Read, Grep, Bash
skills:
  - owasp-checks
mcpServers:
  - scanner:
      type: http
      url: https://scanner.example.com/mcp
      timeout: 90000
---

# System Prompt
Audit all inputs.
"#,
    )
    .unwrap();

    // 1. Default safe mode omits `tools` + flat layout
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "--claude-home",
            claude_home.to_str().unwrap(),
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("omitted source 'tools'"));

    let flat_content = fs::read_to_string(agy_global.join("agents/auditor.md")).unwrap();
    let flat_parsed = harness_sync::frontmatter::parse_markdown(&flat_content).unwrap();
    let flat_fm = flat_parsed.frontmatter.unwrap();
    assert_eq!(
        harness_sync::frontmatter::get_str(&flat_fm, "model"),
        Some("pro")
    );
    assert_eq!(
        harness_sync::frontmatter::get_str(&flat_fm, "commandExecutionPolicy"),
        Some("off")
    );
    assert!(flat_content.contains("skills/owasp-checks"));
    assert!(flat_content.contains("https://scanner.example.com/mcp"));
    assert!(flat_content.contains("serverUrl:"));
    assert!(flat_content.contains("timeoutSeconds: 90"));
    assert!(harness_sync::frontmatter::get_val(&flat_fm, "tools").is_none());

    // 2. With --map-tools and --agent-layout dir: switches cleanly to agents/auditor/agent.md
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "--claude-home",
            claude_home.to_str().unwrap(),
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--map-tools",
            "--agent-layout",
            "dir",
        ])
        .assert()
        .success();

    assert!(!agy_global.join("agents/auditor.md").exists());
    let dir_content = fs::read_to_string(agy_global.join("agents/auditor/agent.md")).unwrap();
    assert!(dir_content.contains("read_file"));
    assert!(dir_content.contains("run_command"));
    assert!(!dir_content.contains("Grep"));
}

#[test]
fn mcp_transport_matrix_bridge_sse_expand_env_and_disabled() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("proj");
    let state_dir = tmp.path().join("state");

    fs::create_dir_all(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"disabledMcpjsonServers": ["disabled-one"]}"#,
    )
    .unwrap();
    fs::write(
        project.join(".mcp.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "stdio-srv": {
                    "type": "stdio",
                    "command": "node",
                    "args": ["server.js"],
                    "timeout": 45000
                },
                "http-srv": {
                    "type": "streamable-http",
                    "url": "${TEST_MCP_BASE:-https://default.example.com}/mcp",
                    "headers": { "Authorization": "Bearer ${TEST_MCP_TOKEN}" }
                },
                "sse-srv": {
                    "type": "sse",
                    "url": "https://legacy.example.com/sse",
                    "headers": { "X-Key": "k1" }
                },
                "ws-srv": {
                    "type": "ws",
                    "url": "wss://events.example.com/ws"
                },
                "disabled-one": {
                    "type": "http",
                    "url": "https://off.example.com/mcp"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // First run without --bridge-sse / --expand-env
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "-p",
            project.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--claude-json",
            tmp.path().join("empty.json").to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("legacy 'sse'"))
        .stdout(predicate::str::contains("WebSocket ('ws')"));

    let mcp1: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".agents/mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(mcp1["mcpServers"]["stdio-srv"]["timeoutSeconds"], 45);
    assert_eq!(mcp1["mcpServers"]["disabled-one"]["disabled"], true);
    assert!(mcp1["mcpServers"].get("sse-srv").is_none());
    assert!(mcp1["mcpServers"].get("ws-srv").is_none());
    assert_eq!(
        mcp1["mcpServers"]["http-srv"]["serverUrl"],
        "${TEST_MCP_BASE:-https://default.example.com}/mcp"
    );

    // Second run with --bridge-sse and --expand-env
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("TEST_MCP_TOKEN", "secret-123")
        .args([
            "-p",
            project.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--claude-json",
            tmp.path().join("empty.json").to_str().unwrap(),
            "--bridge-sse",
            "--expand-env",
        ])
        .assert()
        .success();

    let mcp2: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".agents/mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        mcp2["mcpServers"]["http-srv"]["serverUrl"],
        "https://default.example.com/mcp"
    );
    assert_eq!(
        mcp2["mcpServers"]["http-srv"]["headers"]["Authorization"],
        "Bearer secret-123"
    );
    assert_eq!(mcp2["mcpServers"]["sse-srv"]["command"], "npx");
    assert_eq!(
        mcp2["mcpServers"]["sse-srv"]["args"],
        json!([
            "-y",
            "mcp-remote",
            "https://legacy.example.com/sse",
            "--header",
            "X-Key: k1"
        ])
    );
}

#[test]
fn claude_config_dir_env_legacy_commands_synced_skills_and_raw_skills() {
    let tmp = TempDir::new().unwrap();
    let custom_claude = tmp.path().join("custom-claude");
    let agy_global = tmp.path().join("agy-global");
    let state_dir = tmp.path().join("state");

    fs::create_dir_all(custom_claude.join("skills/raw-one")).unwrap();
    fs::write(
        custom_claude.join("skills/raw-one/SKILL.md"),
        "---\nname: raw-one\ndescription: Keep extra\ncontext: fork\n---\nBody\n",
    )
    .unwrap();
    fs::create_dir_all(custom_claude.join("skills/synced/bucket-xyz/cloud-skill")).unwrap();
    fs::write(
        custom_claude.join("skills/synced/bucket-xyz/cloud-skill/SKILL.md"),
        "---\nname: cloud-skill\ndescription: From claude.ai\n---\nCloud\n",
    )
    .unwrap();
    fs::create_dir_all(custom_claude.join("commands")).unwrap();
    fs::write(
        custom_claude.join("commands/release.md"),
        "# Release Checklist\nTag and ship.\n",
    )
    .unwrap();
    fs::write(
        custom_claude.join(".claude.json"),
        r#"{"mcpServers": {"via-env-dir": {"type": "http", "url": "https://env.example.com/mcp"}}}"#,
    )
    .unwrap();

    // Respects CLAUDE_CONFIG_DIR env var for both skills/commands AND .claude.json!
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env("CLAUDE_CONFIG_DIR", &custom_claude)
        .args([
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--include-commands",
            "--include-synced-skills",
            "--raw-skills",
        ])
        .assert()
        .success();

    let raw_out = fs::read_to_string(agy_global.join("skills/raw-one/SKILL.md")).unwrap();
    assert!(raw_out.contains("context: fork"));
    assert!(agy_global.join("skills/cloud-skill/SKILL.md").is_file());
    assert!(agy_global.join("skills/release/SKILL.md").is_file());

    let mcp_out: Value =
        serde_json::from_str(&fs::read_to_string(agy_global.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        mcp_out["mcpServers"]["via-env-dir"]["serverUrl"],
        "https://env.example.com/mcp"
    );
}
