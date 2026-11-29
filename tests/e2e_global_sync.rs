use std::fs;
use std::path::PathBuf;

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;

struct IsolatedEnv {
    _tmp: TempDir,
    claude_home: PathBuf,
    claude_json: PathBuf,
    agy_global: PathBuf,
    agy_cli: PathBuf,
    state_dir: PathBuf,
}

impl IsolatedEnv {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        Self {
            claude_home: root.join(".claude"),
            claude_json: root.join(".claude.json"),
            agy_global: root.join(".gemini/config"),
            agy_cli: root.join(".gemini/antigravity-cli"),
            state_dir: root.join("state"),
            _tmp: tmp,
        }
    }

    fn cmd(&self) -> Command {
        let mut c = assert_cmd::cargo::cargo_bin_cmd!("harness-sync");
        c.env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("HARNESS_SYNC_STATE_DIR")
            .arg("--claude-home")
            .arg(&self.claude_home)
            .arg("--claude-json")
            .arg(&self.claude_json)
            .arg("--agy-global-dir")
            .arg(&self.agy_global)
            .arg("--agy-cli-dir")
            .arg(&self.agy_cli)
            .arg("--state-dir")
            .arg(&self.state_dir);
        c
    }
}

#[test]
fn global_sync_default_dry_run_idempotent_and_preserves_native_items() {
    let env = IsolatedEnv::new();

    // Pre-existing Antigravity-native skill, agent, and MCP server
    fs::create_dir_all(env.agy_global.join("skills/agy-native")).unwrap();
    fs::write(
        env.agy_global.join("skills/agy-native/SKILL.md"),
        "---\nname: agy-native\ndescription: Native AGY skill\n---\nNative body\n",
    )
    .unwrap();
    fs::create_dir_all(env.agy_global.join("agents")).unwrap();
    fs::write(
        env.agy_global.join("agents/agy-agent.md"),
        "---\nname: agy-agent\ndescription: Native AGY agent\n---\nNative prompt\n",
    )
    .unwrap();
    fs::write(
        env.agy_global.join("mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "native-mcp": { "command": "native-tool" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Claude source skill (with supporting reference file), agent, and MCP server
    fs::create_dir_all(env.claude_home.join("skills/code-audit/references")).unwrap();
    fs::write(
        env.claude_home.join("skills/code-audit/SKILL.md"),
        "---\nname: code-audit\ndescription: Audit code quality\n---\nCheck everything.\n",
    )
    .unwrap();
    fs::write(
        env.claude_home
            .join("skills/code-audit/references/rules.md"),
        "# Rules\nNo unwrap in prod.\n",
    )
    .unwrap();
    fs::create_dir_all(env.claude_home.join("agents")).unwrap();
    fs::write(
        env.claude_home.join("agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Code review specialist\nmodel: sonnet\n---\nReview carefully.\n",
    )
    .unwrap();
    fs::write(
        &env.claude_json,
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "github": {
                    "type": "http",
                    "url": "https://api.githubcopilot.com/mcp/",
                    "headers": { "Authorization": "Bearer test" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. Dry-run makes ZERO filesystem modifications
    env.cmd()
        .arg("--dry-run")
        .assert()
        .success()
        .stdout(predicate::str::contains("[DRY RUN]"))
        .stdout(predicate::str::contains("+1 created"));

    assert!(!env.agy_global.join("skills/code-audit").exists());
    assert!(!env.agy_global.join("agents/reviewer.md").exists());
    let mcp_after_dry: Value =
        serde_json::from_str(&fs::read_to_string(env.agy_global.join("mcp_config.json")).unwrap())
            .unwrap();
    assert!(mcp_after_dry["mcpServers"].get("github").is_none());

    // 2. Real sync creates all 3 categories while preserving all native AGY items
    env.cmd()
        .assert()
        .success()
        .stdout(predicate::str::contains("Skills: +1 created"))
        .stdout(predicate::str::contains("Agents: +1 created"))
        .stdout(predicate::str::contains("MCP Servers: +1 created"));

    assert!(env.agy_global.join("skills/code-audit/SKILL.md").is_file());
    assert!(env
        .agy_global
        .join("skills/code-audit/references/rules.md")
        .is_file());
    assert!(env.agy_global.join("skills/agy-native/SKILL.md").is_file());
    assert!(env.agy_global.join("agents/reviewer.md").is_file());
    assert!(env.agy_global.join("agents/agy-agent.md").is_file());

    let mcp_after: Value =
        serde_json::from_str(&fs::read_to_string(env.agy_global.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        mcp_after["mcpServers"]["github"]["serverUrl"],
        "https://api.githubcopilot.com/mcp/"
    );
    assert_eq!(
        mcp_after["mcpServers"]["native-mcp"]["command"],
        "native-tool"
    );

    // 3. Re-running is idempotent (=1 unchanged across all categories)
    env.cmd()
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Skills: +0 created, ~0 updated, =1 unchanged",
        ))
        .stdout(predicate::str::contains(
            "Agents: +0 created, ~0 updated, =1 unchanged",
        ))
        .stdout(predicate::str::contains(
            "MCP Servers: +0 created, ~0 updated, =1 unchanged",
        ));
}

#[test]
fn conflict_skipped_by_default_and_overwritten_with_force_and_safe_prune() {
    let env = IsolatedEnv::new();

    // Unmanaged native items with the SAME names as Claude items
    fs::create_dir_all(env.agy_global.join("skills/shared-skill")).unwrap();
    fs::write(
        env.agy_global.join("skills/shared-skill/SKILL.md"),
        "---\nname: shared-skill\ndescription: Native version\n---\nNative\n",
    )
    .unwrap();
    fs::create_dir_all(env.agy_global.join("skills/keep-native")).unwrap();
    fs::write(
        env.agy_global.join("skills/keep-native/SKILL.md"),
        "---\nname: keep-native\ndescription: Must survive prune\n---\nKeep\n",
    )
    .unwrap();
    fs::write(
        env.agy_global.join("mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "shared-mcp": { "command": "native-cmd" },
                "keep-native-mcp": { "command": "stay" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Claude items with conflicting names
    fs::create_dir_all(env.claude_home.join("skills/shared-skill")).unwrap();
    fs::write(
        env.claude_home.join("skills/shared-skill/SKILL.md"),
        "---\nname: shared-skill\ndescription: Claude version\n---\nClaude\n",
    )
    .unwrap();
    fs::write(
        &env.claude_json,
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "shared-mcp": { "type": "stdio", "command": "claude-cmd" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Without --force: skips conflicts, leaves native content intact
    env.cmd()
        .assert()
        .success()
        .stdout(predicate::str::contains("!1 skipped"));
    let skill_text =
        fs::read_to_string(env.agy_global.join("skills/shared-skill/SKILL.md")).unwrap();
    assert!(skill_text.contains("Native version"));

    // With --force: adopts and overwrites
    env.cmd()
        .arg("--force")
        .assert()
        .success()
        .stdout(predicate::str::contains("~1 updated"));
    let skill_text2 =
        fs::read_to_string(env.agy_global.join("skills/shared-skill/SKILL.md")).unwrap();
    assert!(skill_text2.contains("Claude version"));

    // Now delete from Claude and run --prune: deletes managed items ONLY, keeps native ones!
    fs::remove_dir_all(env.claude_home.join("skills/shared-skill")).unwrap();
    fs::write(&env.claude_json, r#"{"mcpServers": {}}"#).unwrap();

    env.cmd()
        .arg("--prune")
        .assert()
        .success()
        .stdout(predicate::str::contains("-1 pruned"));

    assert!(!env.agy_global.join("skills/shared-skill").exists());
    assert!(env.agy_global.join("skills/keep-native/SKILL.md").is_file());
    let mcp_after: Value =
        serde_json::from_str(&fs::read_to_string(env.agy_global.join("mcp_config.json")).unwrap())
            .unwrap();
    assert!(mcp_after["mcpServers"].get("shared-mcp").is_none());
    assert!(mcp_after["mcpServers"].get("keep-native-mcp").is_some());
}

#[test]
fn only_filter_and_also_cli_skills_mirror() {
    let env = IsolatedEnv::new();

    fs::create_dir_all(env.claude_home.join("skills/tdd-flow")).unwrap();
    fs::write(
        env.claude_home.join("skills/tdd-flow/SKILL.md"),
        "---\nname: tdd-flow\ndescription: TDD workflow\n---\nRed green refactor.\n",
    )
    .unwrap();
    fs::create_dir_all(env.claude_home.join("agents")).unwrap();
    fs::write(
        env.claude_home.join("agents/auditor.md"),
        "---\nname: auditor\ndescription: Audits\n---\nAudit.\n",
    )
    .unwrap();

    env.cmd()
        .args(["--only", "skills", "--also-cli-skills"])
        .assert()
        .success();

    assert!(env.agy_global.join("skills/tdd-flow/SKILL.md").is_file());
    assert!(env.agy_cli.join("skills/tdd-flow/SKILL.md").is_file());
    assert!(!env.agy_global.join("agents/auditor.md").exists());
}
