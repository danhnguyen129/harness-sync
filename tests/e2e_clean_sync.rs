use std::fs;
use std::path::PathBuf;

use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;

struct CleanTestEnv {
    tmp: TempDir,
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

impl CleanTestEnv {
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
            tmp,
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut c = assert_cmd::cargo::cargo_bin_cmd!("harness-sync");
        c.env("HOME", self.tmp.path())
            .env_remove("CLAUDE_CONFIG_DIR")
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
        fs::create_dir_all(self.claude_home.join("skills/fresh-skill")).unwrap();
        fs::write(
            self.claude_home.join("skills/fresh-skill/SKILL.md"),
            "---\nname: fresh-skill\ndescription: Fresh skill from Claude\n---\nInstructions.\n",
        )
        .unwrap();

        fs::create_dir_all(self.claude_home.join("agents")).unwrap();
        fs::write(
            self.claude_home.join("agents/fresh-agent.md"),
            "---\nname: fresh-agent\ndescription: Fresh agent from Claude\n---\nHelp.\n",
        )
        .unwrap();

        fs::write(
            &self.claude_json,
            serde_json::to_string_pretty(&json!({
                "oauthAccount": { "email": "me@example.com" },
                "mcpServers": {
                    "fresh-mcp": { "type": "stdio", "command": "npx", "args": ["-y", "fresh-srv"] }
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    fn seed_agy_native(&self) {
        fs::create_dir_all(self.agy_global.join("skills/old-native-skill")).unwrap();
        fs::write(
            self.agy_global.join("skills/old-native-skill/SKILL.md"),
            "---\nname: old-native-skill\ndescription: Old native\n---\nOld.\n",
        )
        .unwrap();

        fs::create_dir_all(self.agy_global.join("agents/dir-native-agent")).unwrap();
        fs::write(
            self.agy_global.join("agents/dir-native-agent/agent.md"),
            "---\nname: dir-native-agent\ndescription: Old dir agent\n---\nOld.\n",
        )
        .unwrap();
        fs::write(
            self.agy_global.join("agents/flat-native-agent.md"),
            "---\nname: flat-native-agent\ndescription: Old flat agent\n---\nOld.\n",
        )
        .unwrap();

        fs::write(
            self.agy_global.join("mcp_config.json"),
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "old-native-mcp": { "command": "old-bin" }
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn clean_declined_via_n_empty_enter_and_eof_leaves_target_untouched() {
    let env = CleanTestEnv::new();
    env.seed_claude_source();
    env.seed_agy_native();

    for stdin_input in ["n\n", "\n", ""] {
        env.cmd()
            .args(["--from", "claude", "--to", "agy", "--clean"])
            .write_stdin(stdin_input)
            .assert()
            .success()
            .stderr(predicate::str::contains(
                "[CONFIRM] Force-remove all existing configs",
            ))
            .stderr(predicate::str::contains("old-native-skill"))
            .stderr(predicate::str::contains("old-native-mcp"))
            .stderr(predicate::str::contains(
                "Proceed for Google Antigravity (agy)? [y/N]: ",
            ))
            .stdout(predicate::str::contains("[CANCELLED]"));

        // Native items untouched, source NOT synced
        assert!(env
            .agy_global
            .join("skills/old-native-skill/SKILL.md")
            .is_file());
        assert!(env.agy_global.join("agents/flat-native-agent.md").is_file());
        assert!(env
            .agy_global
            .join("agents/dir-native-agent/agent.md")
            .is_file());
        assert!(!env.agy_global.join("skills/fresh-skill").exists());
        assert!(!env.agy_global.join("agents/fresh-agent.md").exists());
        let mcp: Value = serde_json::from_str(
            &fs::read_to_string(env.agy_global.join("mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert!(mcp["mcpServers"]["old-native-mcp"].is_object());
        assert!(mcp["mcpServers"].get("fresh-mcp").is_none());
    }
}

#[test]
fn clean_confirmed_wipes_native_and_symlinks_safely_before_syncing() {
    let env = CleanTestEnv::new();
    env.seed_claude_source();
    env.seed_agy_native();

    // External folder pointed to by a symlinked skill in AGY -> symlink must be unlinked WITHOUT deleting external folder!
    let external_dir = env.tmp.path().join("external-skill-source");
    fs::create_dir_all(&external_dir).unwrap();
    fs::write(
        external_dir.join("SKILL.md"),
        "---\nname: linked-skill\ndescription: Linked\n---\nDo not delete source!\n",
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&external_dir, env.agy_global.join("skills/linked-skill")).unwrap();

    env.cmd()
        .args(["--from", "claude", "--to", "agy", "--force-clean"])
        .write_stdin("y\n")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Proceed for Google Antigravity (agy)? [y/N]: ",
        ))
        .stdout(predicate::str::contains("Cleaned (before sync):"))
        .stdout(predicate::str::contains("Skills: +1 created"))
        .stdout(predicate::str::contains("Agents: +1 created"))
        .stdout(predicate::str::contains("MCP Servers: +1 created"));

    // All old AGY configs removed; only fresh Claude items remain
    assert!(!env.agy_global.join("skills/old-native-skill").exists());
    assert!(!env.agy_global.join("skills/linked-skill").exists());
    assert!(!env.agy_global.join("agents/flat-native-agent.md").exists());
    assert!(!env.agy_global.join("agents/dir-native-agent").exists());
    assert!(env.agy_global.join("skills/fresh-skill/SKILL.md").is_file());
    assert!(env.agy_global.join("agents/fresh-agent.md").is_file());

    // Symlink target directory on disk MUST still exist intact!
    assert!(external_dir.join("SKILL.md").is_file());

    let mcp: Value =
        serde_json::from_str(&fs::read_to_string(env.agy_global.join("mcp_config.json")).unwrap())
            .unwrap();
    assert!(mcp["mcpServers"].get("old-native-mcp").is_none());
    assert!(mcp["mcpServers"]["fresh-mcp"].is_object());
}

#[test]
fn clean_multi_harness_fanout_prompts_each_harness_independently() {
    let env = CleanTestEnv::new();
    env.seed_claude_source();
    env.seed_agy_native();

    // Seed Codex native items + comments + [projects.*] + [plugins.*]
    fs::create_dir_all(env.codex_skills.join("old-codex-skill")).unwrap();
    fs::write(
        env.codex_skills.join("old-codex-skill/SKILL.md"),
        "---\nname: old-codex-skill\ndescription: Old\n---\nOld\n",
    )
    .unwrap();
    fs::create_dir_all(env.codex_home.join("agents")).unwrap();
    fs::write(
        env.codex_home.join("agents/old_codex_agent.toml"),
        "name = \"old_codex_agent\"\ndescription = \"Old\"\ndeveloper_instructions = \"Old\"\n",
    )
    .unwrap();
    fs::write(
        env.codex_home.join("config.toml"),
        "# Important Codex comment\nmodel = \"gpt-6\"\n\n[projects.\"/my-app\"]\ntrust_level = \"trusted\"\n\n[plugins.\"browser@openai-bundled\"]\nenabled = true\n\n[plugins.my_plugin]\nenabled = true\n\n[mcp_servers.old_codex_mcp]\ncommand = \"old\"\n",
    )
    .unwrap();

    // Seed Pi native items + non-MCP settings
    fs::create_dir_all(env.pi_agent_dir.join("skills/old-pi-skill")).unwrap();
    fs::write(
        env.pi_agent_dir.join("skills/old-pi-skill/SKILL.md"),
        "---\nname: old-pi-skill\ndescription: Old\n---\nOld\n",
    )
    .unwrap();
    fs::write(
        env.pi_agent_dir.join("mcp.json"),
        serde_json::to_string_pretty(&json!({
            "settings": { "idleTimeout": 10 },
            "mcpServers": { "old_pi_mcp": { "command": "old" } }
        }))
        .unwrap(),
    )
    .unwrap();

    // Seed OpenCode native items
    fs::create_dir_all(env.opencode_dir.join("skills/old-oc-skill")).unwrap();
    fs::write(
        env.opencode_dir.join("skills/old-oc-skill/SKILL.md"),
        "---\nname: old-oc-skill\ndescription: Old\n---\nOld\n",
    )
    .unwrap();

    // Decline agy, confirm codex, confirm pi, decline opencode
    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy,codex,pi,opencode",
            "--clean",
        ])
        .write_stdin("n\ny\nyes\nN\n")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Proceed for Google Antigravity (agy)? [y/N]: ",
        ))
        .stderr(predicate::str::contains(
            "Proceed for OpenAI Codex CLI (codex)? [y/N]: ",
        ))
        .stderr(predicate::str::contains(
            "Proceed for Pi Coding Agent (pi)? [y/N]: ",
        ))
        .stderr(predicate::str::contains(
            "Proceed for OpenCode (opencode)? [y/N]: ",
        ))
        .stdout(predicate::str::contains(
            "claude -> agy, global) [CANCELLED]",
        ))
        .stdout(predicate::str::contains(
            "claude -> opencode, global) [CANCELLED]",
        ));

    // AGY & OpenCode declined -> native preserved, source NOT synced
    assert!(env
        .agy_global
        .join("skills/old-native-skill/SKILL.md")
        .is_file());
    assert!(!env.agy_global.join("skills/fresh-skill").exists());
    assert!(env
        .opencode_dir
        .join("skills/old-oc-skill/SKILL.md")
        .is_file());
    assert!(!env.opencode_dir.join("skills/fresh-skill").exists());

    // Codex confirmed -> native wiped, fresh synced, comments + [projects.*] + [plugins.*] preserved
    assert!(!env.codex_skills.join("old-codex-skill").exists());
    assert!(!env.codex_home.join("agents/old_codex_agent.toml").exists());
    assert!(env.codex_skills.join("fresh-skill/SKILL.md").is_file());
    assert!(env.codex_home.join("agents/fresh-agent.toml").is_file());
    let codex_toml = fs::read_to_string(env.codex_home.join("config.toml")).unwrap();
    assert!(codex_toml.contains("# Important Codex comment"));
    assert!(codex_toml.contains("model = \"gpt-6\""));
    assert!(codex_toml.contains("[projects.\"/my-app\"]"));
    assert!(codex_toml.contains("browser@openai-bundled"));
    assert!(!codex_toml.contains("my_plugin"));
    assert!(!codex_toml.contains("old_codex_mcp"));
    assert!(codex_toml.contains("fresh-mcp"));

    // Pi confirmed -> native wiped, fresh synced, top-level settings preserved
    assert!(!env.pi_agent_dir.join("skills/old-pi-skill").exists());
    assert!(env
        .pi_agent_dir
        .join("skills/fresh-skill/SKILL.md")
        .is_file());
    let pi_mcp: Value =
        serde_json::from_str(&fs::read_to_string(env.pi_agent_dir.join("mcp.json")).unwrap())
            .unwrap();
    assert_eq!(pi_mcp["settings"]["idleTimeout"], 10);
    assert!(pi_mcp["mcpServers"].get("old_pi_mcp").is_none());
    assert!(pi_mcp["mcpServers"]["fresh-mcp"].is_object());
}

#[test]
fn clean_respects_only_filter_and_preserves_shared_files_in_claude_and_opencode() {
    let env = CleanTestEnv::new();
    env.seed_claude_source();

    // OpenCode target has native skill, agent, model, provider, plus V1 & V2 MCPs
    fs::create_dir_all(env.opencode_dir.join("skills/keep-oc-skill")).unwrap();
    fs::write(
        env.opencode_dir.join("skills/keep-oc-skill/SKILL.md"),
        "---\nname: keep-oc-skill\ndescription: Keep me\n---\nKeep\n",
    )
    .unwrap();
    fs::write(
        env.opencode_dir.join("opencode.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://opencode.ai/config.json",
            "model": "anthropic/claude-sonnet-5-5",
            "provider": { "anthropic": {} },
            "mcp": {
                "legacy_v1": { "type": "local", "command": ["old-v1"] },
                "servers": {
                    "old_v2": { "type": "remote", "url": "https://old.example.com/mcp" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // --only mcp --clean -> ONLY MCP entries cleared; skills untouched!
    env.cmd()
        .args([
            "--from", "claude", "--to", "opencode", "--only", "mcp", "--clean", "-y",
        ])
        .assert()
        .success();

    assert!(env
        .opencode_dir
        .join("skills/keep-oc-skill/SKILL.md")
        .is_file());
    assert!(!env.opencode_dir.join("skills/fresh-skill").exists());
    let oc_json: Value =
        serde_json::from_str(&fs::read_to_string(env.opencode_dir.join("opencode.json")).unwrap())
            .unwrap();
    assert_eq!(oc_json["model"], "anthropic/claude-sonnet-5-5");
    assert!(oc_json["provider"].is_object());
    assert!(oc_json["mcp"].get("legacy_v1").is_none());
    assert!(oc_json["mcp"]["servers"].get("old_v2").is_none());
    assert!(oc_json["mcp"]["servers"]["fresh-mcp"].is_object());

    // Reverse sync opencode -> claude with --only mcp --clean -y: preserves oauthAccount in ~/.claude.json
    env.cmd()
        .args([
            "--from", "opencode", "--to", "claude", "--only", "mcp", "--clean", "-y",
        ])
        .assert()
        .success();

    let cj: Value = serde_json::from_str(&fs::read_to_string(&env.claude_json).unwrap()).unwrap();
    assert_eq!(cj["oauthAccount"]["email"], "me@example.com");
    assert!(cj["mcpServers"]["fresh-mcp"].is_object());
}

#[test]
fn clean_protects_shared_skills_directory_in_project_scope_codex_to_agy() {
    let env = CleanTestEnv::new();
    let ws = env.tmp.path().join("workspace");
    // Shared `.agents/skills/` used by BOTH codex and agy in project scope!
    fs::create_dir_all(ws.join(".agents/skills/shared-skill")).unwrap();
    fs::write(
        ws.join(".agents/skills/shared-skill/SKILL.md"),
        "---\nname: shared-skill\ndescription: Shared\n---\nMust survive!\n",
    )
    .unwrap();
    // Codex source agent & MCP
    fs::create_dir_all(ws.join(".codex/agents")).unwrap();
    fs::write(
        ws.join(".codex/agents/codex_bot.toml"),
        "name = \"codex_bot\"\ndescription = \"From Codex\"\ndeveloper_instructions = \"Go.\"\n",
    )
    .unwrap();
    fs::write(
        ws.join(".codex/config.toml"),
        "[mcp_servers.codex_srv]\ncommand = \"codex-mcp\"\n",
    )
    .unwrap();
    // Pre-existing native AGY agent & MCP (not shared -> should be wiped)
    fs::create_dir_all(ws.join(".agents/agents")).unwrap();
    fs::write(
        ws.join(".agents/agents/old-agy.md"),
        "---\nname: old-agy\ndescription: Old\n---\nOld\n",
    )
    .unwrap();
    fs::write(
        ws.join(".agents/mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": { "old-agy-srv": { "command": "old" } }
        }))
        .unwrap(),
    )
    .unwrap();

    env.cmd()
        .args([
            "--from",
            "codex",
            "--to",
            "agy",
            "-p",
            ws.to_str().unwrap(),
            "--clean",
            "-y",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Skipped removing shared skills directory",
        ));

    // Shared skills directory MUST survive!
    assert!(ws.join(".agents/skills/shared-skill/SKILL.md").is_file());
    // Non-shared agents & MCP were cleaned and replaced
    assert!(!ws.join(".agents/agents/old-agy.md").exists());
    assert!(ws.join(".agents/agents/codex_bot.md").is_file());
    let mcp: Value =
        serde_json::from_str(&fs::read_to_string(ws.join(".agents/mcp_config.json")).unwrap())
            .unwrap();
    assert!(mcp["mcpServers"].get("old-agy-srv").is_none());
    assert!(mcp["mcpServers"]["codex_srv"].is_object());
}

#[test]
fn clean_dry_run_skips_prompt_deletes_nothing_and_previews_clean_and_create() {
    let env = CleanTestEnv::new();
    env.seed_claude_source();
    env.seed_agy_native();

    // Add an unmanaged colliding skill name with DIFFERENT content to verify dry-run does NOT report SkippedConflict
    fs::create_dir_all(env.agy_global.join("skills/fresh-skill")).unwrap();
    fs::write(
        env.agy_global.join("skills/fresh-skill/SKILL.md"),
        "---\nname: fresh-skill\ndescription: Different unmanaged version\n---\nOld body.\n",
    )
    .unwrap();

    // No stdin supplied; --dry-run must NOT block or delete anything
    env.cmd()
        .args(["--from", "claude", "--to", "agy", "--clean", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[DRY RUN]"))
        .stdout(predicate::str::contains(
            "Cleaned (would remove before sync): -2 skills, -2 agents, -1 MCP servers",
        ))
        .stdout(predicate::str::contains("Skills: +1 created"))
        .stdout(predicate::str::contains("Agents: +1 created"))
        .stdout(predicate::str::contains("MCP Servers: +1 created"));

    // Nothing modified on disk
    assert!(env
        .agy_global
        .join("skills/old-native-skill/SKILL.md")
        .is_file());
    assert!(env.agy_global.join("agents/flat-native-agent.md").is_file());
    let body = fs::read_to_string(env.agy_global.join("skills/fresh-skill/SKILL.md")).unwrap();
    assert!(body.contains("Different unmanaged version"));
}
