use std::fs;
use std::path::PathBuf;

use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;

struct MultiHarnessEnv {
    _tmp: TempDir,
    claude_home: PathBuf,
    claude_json: PathBuf,
    agy_global: PathBuf,
    agy_cli: PathBuf,
    codex_home: PathBuf,
    codex_skills: PathBuf,
    pi_agent_dir: PathBuf,
    opencode_dir: PathBuf,
    state_dir: PathBuf,
}

impl MultiHarnessEnv {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        Self {
            claude_home: root.join(".claude"),
            claude_json: root.join(".claude.json"),
            agy_global: root.join(".gemini/config"),
            agy_cli: root.join(".gemini/antigravity-cli"),
            codex_home: root.join(".codex"),
            codex_skills: root.join(".agents/skills"),
            pi_agent_dir: root.join(".pi/agent"),
            opencode_dir: root.join(".config/opencode"),
            state_dir: root.join("state"),
            _tmp: tmp,
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut c = assert_cmd::cargo::cargo_bin_cmd!("harness-sync");
        c.env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("PI_CODING_AGENT_DIR")
            .env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("HARNESS_SYNC_STATE_DIR")
            .arg("--skip-version-check")
            .arg("--claude-home")
            .arg(&self.claude_home)
            .arg("--claude-json")
            .arg(&self.claude_json)
            .arg("--agy-global-dir")
            .arg(&self.agy_global)
            .arg("--agy-cli-dir")
            .arg(&self.agy_cli)
            .arg("--codex-home")
            .arg(&self.codex_home)
            .arg("--codex-skills-dir")
            .arg(&self.codex_skills)
            .arg("--pi-agent-dir")
            .arg(&self.pi_agent_dir)
            .arg("--opencode-config-dir")
            .arg(&self.opencode_dir)
            .arg("--state-dir")
            .arg(&self.state_dir);
        c
    }

    fn seed_claude_source(&self) {
        fs::create_dir_all(self.claude_home.join("skills/tdd/scripts")).unwrap();
        fs::write(
            self.claude_home.join("skills/tdd/SKILL.md"),
            "---\nname: tdd\ndescription: Test driven development workflow\n---\nWrite failing test first.\n",
        )
        .unwrap();
        fs::write(
            self.claude_home.join("skills/tdd/scripts/run.sh"),
            "#!/bin/sh\necho ok\n",
        )
        .unwrap();

        fs::create_dir_all(self.claude_home.join("agents")).unwrap();
        fs::write(
            self.claude_home.join("agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Code review specialist\nmodel: haiku\npermissionMode: plan\ntools: Read, Grep, Bash\n---\nInspect diffs carefully.\n",
        )
        .unwrap();

        fs::write(
            &self.claude_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "local-db": {
                        "type": "stdio",
                        "command": "uvx",
                        "args": ["mcp-server-sqlite", "--db", "app.db"],
                        "env": { "SQLITE_MODE": "${DB_MODE}" },
                        "timeout": 90000
                    },
                    "github": {
                        "type": "http",
                        "url": "https://api.githubcopilot.com/mcp/",
                        "headers": {
                            "Authorization": "Bearer ${GITHUB_PAT}",
                            "X-Static": "v1"
                        },
                        "disabled": true
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn claude_to_codex_preserves_toml_comments_and_projects_and_prunes_safely() {
    let env = MultiHarnessEnv::new();
    env.seed_claude_source();

    // Existing Codex config.toml with user comments, [projects], and native MCP server
    fs::create_dir_all(&env.codex_home).unwrap();
    fs::write(
        env.codex_home.join("config.toml"),
        r#"# User's custom Codex config comment
model = "gpt-6.2-sol"

[projects."/Users/dev/app"]
trust_level = "trusted"

[mcp_servers.native_codex]
command = "node"
args = ["native.js"]
"#,
    )
    .unwrap();

    env.cmd()
        .args(["--from", "claude", "--to", "codex"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Skills: +1 created"))
        .stdout(predicate::str::contains("Agents: +1 created"))
        .stdout(predicate::str::contains("MCP Servers: +2 created"));

    // Verify skills in ~/.agents/skills
    assert!(env.codex_skills.join("tdd/SKILL.md").is_file());
    assert!(env.codex_skills.join("tdd/scripts/run.sh").is_file());

    // Verify standalone TOML custom agent in ~/.codex/agents/reviewer.toml
    let agent_toml = fs::read_to_string(env.codex_home.join("agents/reviewer.toml")).unwrap();
    assert!(agent_toml.contains("name = \"reviewer\""));
    assert!(agent_toml.contains("description = \"Code review specialist\""));
    assert!(agent_toml.contains("model = \"gpt-6-luna\""));
    assert!(agent_toml.contains("developer_instructions"));

    // Verify lossless config.toml edit preserved comment, [projects], and native_codex!
    let config_toml = fs::read_to_string(env.codex_home.join("config.toml")).unwrap();
    assert!(config_toml.contains("# User's custom Codex config comment"));
    assert!(config_toml.contains("[projects.\"/Users/dev/app\"]"));
    assert!(config_toml.contains("[mcp_servers.native_codex]"));
    assert!(config_toml.contains("bearer_token_env_var = \"GITHUB_PAT\""));
    assert!(config_toml.contains("tool_timeout_sec = 90"));
    assert!(config_toml.contains("enabled = false"));

    // Delete `github` from Claude and --prune -> removes github, keeps native_codex!
    fs::write(
        &env.claude_json,
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "local-db": {
                    "type": "stdio",
                    "command": "uvx",
                    "args": ["mcp-server-sqlite", "--db", "app.db"],
                    "env": { "SQLITE_MODE": "${DB_MODE}" },
                    "timeout": 90000
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    env.cmd()
        .args(["--from", "claude", "--to", "codex", "--prune"])
        .assert()
        .success()
        .stdout(predicate::str::contains("-1 pruned"));

    let config_after = fs::read_to_string(env.codex_home.join("config.toml")).unwrap();
    assert!(!config_after.contains("[mcp_servers.github]"));
    assert!(config_after.contains("[mcp_servers.native_codex]"));
    assert!(config_after.contains("[mcp_servers.local-db]"));
}

#[test]
fn claude_to_pi_syncs_skills_agents_and_mcp_json() {
    let env = MultiHarnessEnv::new();
    env.seed_claude_source();

    // Native Pi MCP server + autoEnableCodemode preserved
    fs::create_dir_all(&env.pi_agent_dir).unwrap();
    fs::write(
        env.pi_agent_dir.join("mcp.json"),
        serde_json::to_string_pretty(&json!({
            "autoEnableCodemode": false,
            "mcpServers": {
                "pi-native": { "command": "pi-helper" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    env.cmd()
        .args(["--from", "claude", "--to", "pi"])
        .assert()
        .success()
        .stdout(predicate::str::contains("subagent"));

    assert!(env.pi_agent_dir.join("skills/tdd/SKILL.md").is_file());
    let pi_agent = fs::read_to_string(env.pi_agent_dir.join("agents/reviewer.md")).unwrap();
    assert!(pi_agent.contains("tools: read, grep, bash"));

    let pi_mcp: Value =
        serde_json::from_str(&fs::read_to_string(env.pi_agent_dir.join("mcp.json")).unwrap())
            .unwrap();
    assert_eq!(pi_mcp["autoEnableCodemode"], false);
    assert_eq!(pi_mcp["mcpServers"]["pi-native"]["command"], "pi-helper");
    assert_eq!(pi_mcp["mcpServers"]["local-db"]["timeout"], 90);
    assert_eq!(pi_mcp["mcpServers"]["github"]["enabled"], false);
    assert_eq!(
        pi_mcp["mcpServers"]["github"]["url"],
        "https://api.githubcopilot.com/mcp/"
    );
}

#[test]
fn claude_to_opencode_v2_and_v1_schemas_with_jsonc_input() {
    let env = MultiHarnessEnv::new();
    env.seed_claude_source();

    // Pre-existing OpenCode JSONC file with comments & native server
    fs::create_dir_all(&env.opencode_dir).unwrap();
    fs::write(
        env.opencode_dir.join("opencode.jsonc"),
        r#"{
            // existing OpenCode config
            "$schema": "https://opencode.ai/config.json",
            "model": "anthropic/claude-sonnet-5-5",
            "mcp": {
                "servers": {
                    "oc-native": {
                        "type": "local",
                        "command": ["oc-tool"],
                    },
                },
            },
        }"#,
    )
    .unwrap();

    // 1. Default V2 schema writes to `mcp.servers`, uses `{env:VAR}`, `timeout.execution`, `disabled`
    env.cmd()
        .args(["--from", "claude", "--to", "opencode"])
        .assert()
        .success();

    assert!(env.opencode_dir.join("skills/tdd/SKILL.md").is_file());
    let oc_agent = fs::read_to_string(env.opencode_dir.join("agents/reviewer.md")).unwrap();
    assert!(oc_agent.contains("permissions:"));
    assert!(oc_agent.contains("action: edit"));
    assert!(oc_agent.contains("effect: deny"));

    let oc_cfg: Value =
        serde_json::from_str(&fs::read_to_string(env.opencode_dir.join("opencode.jsonc")).unwrap())
            .unwrap();
    assert_eq!(oc_cfg["model"], "anthropic/claude-sonnet-5-5");
    assert!(oc_cfg["mcp"]["servers"]["oc-native"].is_object());
    assert_eq!(
        oc_cfg["mcp"]["servers"]["local-db"]["command"],
        json!(["uvx", "mcp-server-sqlite", "--db", "app.db"])
    );
    assert_eq!(
        oc_cfg["mcp"]["servers"]["local-db"]["environment"]["SQLITE_MODE"],
        "{env:DB_MODE}"
    );
    assert_eq!(
        oc_cfg["mcp"]["servers"]["local-db"]["timeout"]["execution"],
        90000
    );
    assert_eq!(
        oc_cfg["mcp"]["servers"]["github"]["headers"]["Authorization"],
        "Bearer {env:GITHUB_PAT}"
    );
    assert_eq!(oc_cfg["mcp"]["servers"]["github"]["disabled"], true);

    // 2. V1 schema writes directly under `mcp.<name>`, uses `enabled: false` and integer `timeout`
    let env_v1 = MultiHarnessEnv::new();
    env_v1.seed_claude_source();
    env_v1
        .cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "opencode",
            "--opencode-schema",
            "v1",
        ])
        .assert()
        .success();

    let oc_v1: Value = serde_json::from_str(
        &fs::read_to_string(env_v1.opencode_dir.join("opencode.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(oc_v1["mcp"]["local-db"]["timeout"], 90000);
    assert_eq!(oc_v1["mcp"]["github"]["enabled"], false);
    assert!(oc_v1["mcp"].get("servers").is_none());
}

#[test]
fn reverse_cross_harness_and_multi_target_fan_out_and_shared_path_safety() {
    let env = MultiHarnessEnv::new();
    env.seed_claude_source();

    // 1. Fan-out from Claude -> all 4 other harnesses in a SINGLE command!
    env.cmd()
        .args(["--from", "claude", "--to", "agy,codex,pi,opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("claude -> agy"))
        .stdout(predicate::str::contains("claude -> codex"))
        .stdout(predicate::str::contains("claude -> pi"))
        .stdout(predicate::str::contains("claude -> opencode"));

    assert!(env.agy_global.join("skills/tdd/SKILL.md").is_file());
    assert!(env.codex_skills.join("tdd/SKILL.md").is_file());
    assert!(env.pi_agent_dir.join("skills/tdd/SKILL.md").is_file());
    assert!(env.opencode_dir.join("skills/tdd/SKILL.md").is_file());

    // 2. Reverse sync: Codex -> fresh Claude!
    let env_rev = MultiHarnessEnv::new();
    fs::create_dir_all(&env_rev.codex_home).unwrap();
    fs::create_dir_all(env_rev.codex_skills.join("deploy")).unwrap();
    fs::write(
        env_rev.codex_skills.join("deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Ship build\n---\nRun deploy.\n",
    )
    .unwrap();
    fs::create_dir_all(env_rev.codex_home.join("agents")).unwrap();
    fs::write(
        env_rev.codex_home.join("agents/scout.toml"),
        "name = \"scout\"\ndescription = \"Fast scanner\"\nmodel = \"gpt-6-luna\"\ndeveloper_instructions = \"Scan files.\"\n",
    )
    .unwrap();
    fs::write(
        env_rev.codex_home.join("config.toml"),
        "[mcp_servers.docs]\nurl = \"https://docs.example.com/mcp\"\nbearer_token_env_var = \"DOCS_TOK\"\ntool_timeout_sec = 45\n",
    )
    .unwrap();

    env_rev
        .cmd()
        .args(["--from", "codex", "--to", "claude"])
        .assert()
        .success();

    assert!(env_rev.claude_home.join("skills/deploy/SKILL.md").is_file());
    let claude_agent = fs::read_to_string(env_rev.claude_home.join("agents/scout.md")).unwrap();
    assert!(claude_agent.contains("model: haiku"));
    let cj: Value =
        serde_json::from_str(&fs::read_to_string(&env_rev.claude_json).unwrap()).unwrap();
    assert_eq!(cj["mcpServers"]["docs"]["type"], "http");
    assert_eq!(cj["mcpServers"]["docs"]["timeout"], 45000);
    assert_eq!(
        cj["mcpServers"]["docs"]["headers"]["Authorization"],
        "Bearer ${DOCS_TOK}"
    );

    // 3. Shared-path safety: `agy -> codex` on a project where both share `.agents/skills/`!
    let proj_tmp = TempDir::new().unwrap();
    let proj = proj_tmp.path();
    fs::create_dir_all(proj.join(".agents/skills/shared-one")).unwrap();
    fs::write(
        proj.join(".agents/skills/shared-one/SKILL.md"),
        "---\nname: shared-one\ndescription: Must not be clobbered\n---\nImportant\n",
    )
    .unwrap();

    env.cmd()
        .args([
            "--from",
            "agy",
            "--to",
            "codex",
            "-p",
            proj.to_str().unwrap(),
            "--force",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("shared skills directory"));

    assert_eq!(
        fs::read_to_string(proj.join(".agents/skills/shared-one/SKILL.md")).unwrap(),
        "---\nname: shared-one\ndescription: Must not be clobbered\n---\nImportant\n"
    );

    // 4. Same-harness rejection (`--from codex --to codex`)
    env.cmd()
        .args(["--from", "codex", "--to", "codex"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be the same"));
}
