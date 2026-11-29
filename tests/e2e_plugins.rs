use std::fs;
use std::path::{Path, PathBuf};

use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;

struct PluginTestEnv {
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

impl PluginTestEnv {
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

    fn seed_claude_plugins(&self, project_repo: &Path) {
        let cache = self.claude_home.join("plugins/cache");

        // 1. Enabled global plugin with nested skills declared in `.claude-plugin/plugin.json`
        let nested_plug = cache.join("official/nested-kit/1.3.1");
        fs::create_dir_all(nested_plug.join(".claude-plugin")).unwrap();
        fs::create_dir_all(nested_plug.join("skills/engineering/unit-testing")).unwrap();
        fs::create_dir_all(nested_plug.join("skills/productivity/design-check")).unwrap();
        fs::write(
            nested_plug.join(".claude-plugin/plugin.json"),
            serde_json::to_string_pretty(&json!({
                "name": "nested-kit",
                "version": "1.3.1",
                "description": "Engineering kit with nested skills",
                "author": { "name": "Test Author", "url": "https://example.com" },
                "skills": [
                    "./skills/engineering/unit-testing",
                    "./skills/productivity/design-check"
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            nested_plug.join("skills/engineering/unit-testing/SKILL.md"),
            "---\nname: unit-testing\ndescription: Red-green-refactor\n---\nWrite tests first.\n",
        )
        .unwrap();
        fs::write(
            nested_plug.join("skills/productivity/design-check/SKILL.md"),
            "---\nname: design-check\ndescription: Interview design\n---\nAsk hard questions.\n",
        )
        .unwrap();

        // 2. Enabled global plugin with agent, bare `.mcp.json` (using `${CLAUDE_PLUGIN_ROOT}`), rules, hooks, and `.opencode/plugins/bundle.js`
        let rich_plug = cache.join("custom/rich-kit/2.0.0");
        fs::create_dir_all(rich_plug.join(".claude-plugin")).unwrap();
        fs::create_dir_all(rich_plug.join("skills/helper")).unwrap();
        fs::create_dir_all(rich_plug.join("agents")).unwrap();
        fs::create_dir_all(rich_plug.join("hooks")).unwrap();
        fs::create_dir_all(rich_plug.join(".opencode/plugins")).unwrap();
        fs::write(
            rich_plug.join(".claude-plugin/plugin.json"),
            serde_json::to_string_pretty(&json!({
                "name": "rich-kit",
                "version": "2.0.0",
                "description": "Rich multi-capability plugin"
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            rich_plug.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: Helper skill\n---\nHelp.\n",
        )
        .unwrap();
        fs::write(
            rich_plug.join("agents/auditor.md"),
            "---\nname: auditor\ndescription: Audits code\nmodel: sonnet\ntools: Read, Grep\n---\nAudit carefully.\n",
        )
        .unwrap();
        fs::write(
            rich_plug.join(".mcp.json"),
            serde_json::to_string_pretty(&json!({
                "docs-mcp": { "type": "http", "url": "https://docs.example.com/mcp" },
                "plug-srv": { "type": "stdio", "command": "${CLAUDE_PLUGIN_ROOT}/bin/run" }
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            rich_plug.join("CLAUDE.md"),
            "# Rich Kit Rules\nFollow guidelines.\n",
        )
        .unwrap();
        fs::write(
            rich_plug.join("hooks/hooks.json"),
            r#"{"hooks":{"SessionStart":[]}}"#,
        )
        .unwrap();
        fs::write(
            rich_plug.join(".opencode/plugins/rich-kit.js"),
            "export const RichKitPlugin = async () => ({});\n",
        )
        .unwrap();

        // 3. Disabled global plugin (should be skipped unless --include-disabled-plugins)
        let disabled_plug = cache.join("custom/off-kit/1.0.0");
        fs::create_dir_all(disabled_plug.join(".claude-plugin")).unwrap();
        fs::create_dir_all(disabled_plug.join("skills/off-skill")).unwrap();
        fs::write(
            disabled_plug.join(".claude-plugin/plugin.json"),
            r#"{"name":"off-kit","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(
            disabled_plug.join("skills/off-skill/SKILL.md"),
            "---\nname: off-skill\ndescription: Disabled\n---\nOff.\n",
        )
        .unwrap();

        // 4. Project-scoped plugin (only synced when `-p <project_repo>` is used)
        let proj_plug = cache.join("team/repo-kit/1.0.0");
        fs::create_dir_all(proj_plug.join(".claude-plugin")).unwrap();
        fs::create_dir_all(proj_plug.join("skills/repo-skill")).unwrap();
        fs::write(
            proj_plug.join(".claude-plugin/plugin.json"),
            r#"{"name":"repo-kit","version":"1.0.0"}"#,
        )
        .unwrap();
        fs::write(
            proj_plug.join("skills/repo-skill/SKILL.md"),
            "---\nname: repo-skill\ndescription: Repo-only skill\n---\nRepo.\n",
        )
        .unwrap();

        // Write `installed_plugins.json` (version 2)
        fs::create_dir_all(self.claude_home.join("plugins")).unwrap();
        fs::write(
            self.claude_home.join("plugins/installed_plugins.json"),
            serde_json::to_string_pretty(&json!({
                "version": 2,
                "plugins": {
                    "nested-kit@official": [{
                        "scope": "user",
                        "installPath": nested_plug.to_string_lossy(),
                        "version": "1.3.1"
                    }],
                    "rich-kit@custom": [{
                        "scope": "user",
                        "installPath": rich_plug.to_string_lossy(),
                        "version": "2.0.0"
                    }],
                    "off-kit@custom": [{
                        "scope": "user",
                        "installPath": disabled_plug.to_string_lossy(),
                        "version": "1.0.0"
                    }],
                    "repo-kit@team": [{
                        "scope": "project",
                        "projectPath": project_repo.to_string_lossy(),
                        "installPath": proj_plug.to_string_lossy(),
                        "version": "1.0.0"
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // Global settings.json enabling nested-kit & rich-kit, disabling off-kit
        fs::write(
            self.claude_home.join("settings.json"),
            serde_json::to_string_pretty(&json!({
                "model": "sonnet",
                "enabledPlugins": {
                    "nested-kit@official": true,
                    "rich-kit@custom": true,
                    "off-kit@custom": false
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn claude_to_agy_clones_global_and_project_plugins_flattens_nested_skills_and_prunes() {
    let env = PluginTestEnv::new();
    let repo = env.tmp.path().join("my-repo");
    fs::create_dir_all(&repo).unwrap();
    env.seed_claude_plugins(&repo);

    // Pre-existing native AGY plugin (must be preserved!)
    fs::create_dir_all(env.agy_global.join("plugins/native-agy-plug/skills/nat")).unwrap();
    fs::write(
        env.agy_global.join("plugins/native-agy-plug/plugin.json"),
        r#"{"name":"native-agy-plug","version":"1.0.0"}"#,
    )
    .unwrap();
    fs::write(
        env.agy_global
            .join("plugins/native-agy-plug/skills/nat/SKILL.md"),
        "---\nname: nat\ndescription: Native\n---\nKeep.\n",
    )
    .unwrap();

    // 1. Global sync: clones nested-kit & rich-kit, skips disabled off-kit & project repo-kit
    env.cmd()
        .args(["--from", "claude", "--to", "agy", "--only", "plugins"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Plugins: +2 created"))
        .stdout(predicate::str::contains(
            "Skipped disabled Claude plugin 'off-kit@custom'",
        ));

    // Verify nested skills flattened 1-level deep under AGY plugin dir
    assert!(env
        .agy_global
        .join("plugins/nested-kit/plugin.json")
        .is_file());
    assert!(env
        .agy_global
        .join("plugins/nested-kit/skills/unit-testing/SKILL.md")
        .is_file());
    assert!(env
        .agy_global
        .join("plugins/nested-kit/skills/design-check/SKILL.md")
        .is_file());

    // Verify rich-kit: root plugin.json, agent, mcp_config.json with ${PLUGIN_ROOT}, rules/AGENTS.md, no broken hooks.json
    let rich_dir = env.agy_global.join("plugins/rich-kit");
    assert!(rich_dir.join("plugin.json").is_file());
    assert!(rich_dir.join("skills/helper/SKILL.md").is_file());
    assert!(rich_dir.join("agents/auditor.md").is_file());
    assert!(rich_dir.join("rules/AGENTS.md").is_file());
    assert!(!rich_dir.join("hooks.json").exists());
    let mcp: Value =
        serde_json::from_str(&fs::read_to_string(rich_dir.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        mcp["mcpServers"]["docs-mcp"]["serverUrl"],
        "https://docs.example.com/mcp"
    );
    assert_eq!(
        mcp["mcpServers"]["plug-srv"]["command"],
        "${PLUGIN_ROOT}/bin/run"
    );

    // Disabled & project plugins not cloned to global; native AGY plugin preserved
    assert!(!env.agy_global.join("plugins/off-kit").exists());
    assert!(!env.agy_global.join("plugins/repo-kit").exists());
    assert!(env
        .agy_global
        .join("plugins/native-agy-plug/plugin.json")
        .is_file());

    // 2. Idempotent second run
    env.cmd()
        .args(["--from", "claude", "--to", "agy", "--only", "plugins"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Plugins: +0 created, ~0 updated, =2 unchanged",
        ));

    // 3. With --include-disabled-plugins -> clones off-kit too
    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy",
            "--only",
            "plugins",
            "--include-disabled-plugins",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Plugins: +1 created, ~0 updated, =2 unchanged",
        ));
    assert!(env
        .agy_global
        .join("plugins/off-kit/skills/off-skill/SKILL.md")
        .is_file());

    // 4. Prune without --include-disabled-plugins -> removes off-kit, keeps native-agy-plug
    env.cmd()
        .args([
            "--from", "claude", "--to", "agy", "--only", "plugins", "--prune",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("-1 pruned"));
    assert!(!env.agy_global.join("plugins/off-kit").exists());
    assert!(env
        .agy_global
        .join("plugins/native-agy-plug/plugin.json")
        .is_file());

    // 5. Project scope sync -> clones repo-kit into `<repo>/.agents/plugins/repo-kit/`
    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "agy",
            "-p",
            repo.to_str().unwrap(),
            "--only",
            "plugins",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Plugins: +1 created"));
    assert!(repo
        .join(".agents/plugins/repo-kit/skills/repo-skill/SKILL.md")
        .is_file());
    assert!(!repo.join(".agents/plugins/nested-kit").exists());
}

#[test]
fn claude_to_codex_pi_and_opencode_clones_plugins_into_native_formats() {
    let env = PluginTestEnv::new();
    let repo = env.tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    env.seed_claude_plugins(&repo);

    // Seed existing Codex config.toml with comments, [projects.*], and OpenAI built-in plugin
    fs::create_dir_all(&env.codex_home).unwrap();
    fs::write(
        env.codex_home.join("config.toml"),
        "# Keep this comment\nmodel = \"gpt-6\"\n\n[projects.\"/work\"]\ntrust_level = \"trusted\"\n\n[plugins.\"browser@openai-bundled\"]\nenabled = true\n",
    )
    .unwrap();

    // Seed existing Pi settings.json with defaultProvider & remote package
    fs::create_dir_all(&env.pi_agent_dir).unwrap();
    fs::write(
        env.pi_agent_dir.join("settings.json"),
        serde_json::to_string_pretty(&json!({
            "defaultProvider": "github-copilot",
            "packages": ["npm:pi-mcp-adapter"]
        }))
        .unwrap(),
    )
    .unwrap();

    env.cmd()
        .args([
            "--from",
            "claude",
            "--to",
            "codex,pi,opencode",
            "--only",
            "plugins",
        ])
        .assert()
        .success();

    // Verify Codex: plugin cache + root & .codex-plugin manifests + lossless config.toml
    let codex_rich = env
        .codex_home
        .join("plugins/cache/harness-sync/rich-kit/2.0.0");
    assert!(codex_rich.join("plugin.json").is_file());
    assert!(codex_rich.join(".codex-plugin/plugin.json").is_file());
    assert!(codex_rich.join("skills/helper/SKILL.md").is_file());
    assert!(codex_rich.join("agents/auditor.toml").is_file());
    assert!(codex_rich.join(".mcp.json").is_file());
    let codex_toml = fs::read_to_string(env.codex_home.join("config.toml")).unwrap();
    assert!(codex_toml.contains("# Keep this comment"));
    assert!(codex_toml.contains("[projects.\"/work\"]"));
    assert!(codex_toml.contains("browser@openai-bundled"));
    assert!(codex_toml.contains("rich-kit@harness-sync"));
    assert!(codex_toml.contains("nested-kit@harness-sync"));

    // Verify Pi: local packages with package.json `pi.skills` + settings.json registration preserving existing keys
    let pi_nested = env.pi_agent_dir.join("packages/nested-kit");
    assert!(pi_nested.join("skills/unit-testing/SKILL.md").is_file());
    let pi_pkg: Value =
        serde_json::from_str(&fs::read_to_string(pi_nested.join("package.json")).unwrap()).unwrap();
    assert_eq!(pi_pkg["pi"]["skills"][0], "./skills");
    let pi_settings: Value =
        serde_json::from_str(&fs::read_to_string(env.pi_agent_dir.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(pi_settings["defaultProvider"], "github-copilot");
    let pkgs = pi_settings["packages"].as_array().unwrap();
    assert!(pkgs.iter().any(|v| v == "npm:pi-mcp-adapter"));
    assert!(pkgs.iter().any(|v| v == "./packages/nested-kit"));
    assert!(pkgs.iter().any(|v| v == "./packages/rich-kit"));

    // Verify OpenCode: native `.opencode/plugins/rich-kit.js` copied directly + bundle cloned
    assert!(env.opencode_dir.join("plugins/rich-kit.js").is_file());
    assert!(env
        .opencode_dir
        .join("plugins/nested-kit/skills/unit-testing/SKILL.md")
        .is_file());
}

#[test]
fn reverse_codex_and_agy_to_claude_registers_plugins_and_skips_codex_builtins() {
    let env = PluginTestEnv::new();

    // Seed Codex with 1 built-in plugin (should be skipped!) and 1 user-installed plugin
    let builtin_dir = env
        .codex_home
        .join("plugins/cache/openai-bundled/browser/1.0.0");
    fs::create_dir_all(builtin_dir.join(".codex-plugin")).unwrap();
    fs::write(
        builtin_dir.join(".codex-plugin/plugin.json"),
        r#"{"name":"browser","version":"1.0.0"}"#,
    )
    .unwrap();

    let user_dir = env
        .codex_home
        .join("plugins/cache/openai-curated/workflow-pack/6.3.0");
    fs::create_dir_all(user_dir.join(".codex-plugin")).unwrap();
    fs::create_dir_all(user_dir.join("skills/plan-helper")).unwrap();
    fs::write(
        user_dir.join(".codex-plugin/plugin.json"),
        r#"{"name":"workflow-pack","version":"6.3.0","skills":"./skills/"}"#,
    )
    .unwrap();
    fs::write(
        user_dir.join("skills/plan-helper/SKILL.md"),
        "---\nname: plan-helper\ndescription: Plan workflow steps\n---\nExplore.\n",
    )
    .unwrap();

    fs::write(
        env.codex_home.join("config.toml"),
        "[plugins.\"browser@openai-bundled\"]\nenabled = true\n\n[plugins.\"workflow-pack@openai-curated\"]\nenabled = true\n",
    )
    .unwrap();

    // Existing Claude settings.json with unrelated user preferences
    fs::create_dir_all(&env.claude_home).unwrap();
    fs::write(
        env.claude_home.join("settings.json"),
        serde_json::to_string_pretty(&json!({ "theme": "dark", "model": "opus" })).unwrap(),
    )
    .unwrap();

    env.cmd()
        .args(["--from", "codex", "--to", "claude", "--only", "plugins"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Plugins: +1 created"));

    // Verify workflow-pack cloned & registered, browser built-in skipped, theme preserved
    let claude_sp = env
        .claude_home
        .join("plugins/cache/harness-sync/workflow-pack/6.3.0");
    assert!(claude_sp.join(".claude-plugin/plugin.json").is_file());
    assert!(claude_sp.join("skills/plan-helper/SKILL.md").is_file());
    assert!(!env
        .claude_home
        .join("plugins/cache/harness-sync/browser")
        .exists());

    let reg: Value = serde_json::from_str(
        &fs::read_to_string(env.claude_home.join("plugins/installed_plugins.json")).unwrap(),
    )
    .unwrap();
    assert!(reg["plugins"]["workflow-pack@harness-sync"].is_array());

    let settings: Value =
        serde_json::from_str(&fs::read_to_string(env.claude_home.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["theme"], "dark");
    assert_eq!(
        settings["enabledPlugins"]["workflow-pack@harness-sync"],
        true
    );
}

#[test]
fn clean_with_plugins_prompts_and_preserves_codex_builtins_and_shared_claude_cache() {
    let env = PluginTestEnv::new();
    let repo = env.tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    env.seed_claude_plugins(&repo);

    // Seed Codex with a native user plugin AND an OpenAI built-in plugin + native skill
    let old_user_plug = env
        .codex_home
        .join("plugins/cache/custom/old-user-plug/1.0.0");
    fs::create_dir_all(&old_user_plug).unwrap();
    fs::write(
        old_user_plug.join("plugin.json"),
        r#"{"name":"old-user-plug"}"#,
    )
    .unwrap();

    let builtin_plug = env
        .codex_home
        .join("plugins/cache/openai-bundled/browser/1.0.0");
    fs::create_dir_all(&builtin_plug).unwrap();
    fs::write(builtin_plug.join("plugin.json"), r#"{"name":"browser"}"#).unwrap();

    fs::create_dir_all(env.codex_skills.join("keep-skill")).unwrap();
    fs::write(
        env.codex_skills.join("keep-skill/SKILL.md"),
        "---\nname: keep-skill\ndescription: Keep\n---\nKeep\n",
    )
    .unwrap();

    fs::write(
        env.codex_home.join("config.toml"),
        "# Header\nmodel = \"gpt-6\"\n\n[plugins.\"old-user-plug@custom\"]\nenabled = true\n\n[plugins.\"browser@openai-bundled\"]\nenabled = true\n",
    )
    .unwrap();

    // 1. Decline `--only plugins --clean` -> nothing touched
    env.cmd()
        .args([
            "--from", "claude", "--to", "codex", "--only", "plugins", "--clean",
        ])
        .write_stdin("n\n")
        .assert()
        .success()
        .stderr(predicate::str::contains("old-user-plug@custom"))
        .stderr(predicate::str::contains(
            "Proceed for OpenAI Codex CLI (codex)? [y/N]: ",
        ))
        .stdout(predicate::str::contains("[CANCELLED]"));
    assert!(old_user_plug.exists());

    // 2. Confirm `--only plugins --clean` -> wipes old-user-plug, keeps built-in browser & native skill!
    env.cmd()
        .args([
            "--from", "claude", "--to", "codex", "--only", "plugins", "--clean",
        ])
        .write_stdin("y\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("-1 plugins"))
        .stdout(predicate::str::contains("Plugins: +2 created"));

    assert!(!old_user_plug.exists());
    assert!(builtin_plug.exists());
    assert!(env.codex_skills.join("keep-skill/SKILL.md").is_file());
    let toml = fs::read_to_string(env.codex_home.join("config.toml")).unwrap();
    assert!(toml.contains("# Header"));
    assert!(!toml.contains("old-user-plug@custom"));
    assert!(toml.contains("browser@openai-bundled"));
    assert!(toml.contains("nested-kit@harness-sync"));
}
