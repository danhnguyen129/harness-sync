use std::fs;

use predicates::prelude::*;
use serde_json::{json, Value};
use tempfile::TempDir;

#[test]
fn project_scope_and_local_scope_mcp_precedence_and_gitignore_warning() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("my-project");
    let claude_home = home.join(".claude");
    let claude_json = home.join(".claude.json");
    let agy_global = home.join(".gemini/config");
    let agy_cli = home.join(".gemini/antigravity-cli");
    let state_dir = home.join("state");

    fs::create_dir_all(project.join(".git")).unwrap();
    fs::create_dir_all(project.join(".claude/skills/deploy")).unwrap();
    fs::write(
        project.join(".claude/skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Deploy project\n---\nSteps\n",
    )
    .unwrap();

    // Nested Claude agents in subdirectories must flatten into 1-level `.agents/agents/`
    fs::create_dir_all(project.join(".claude/agents/review/deep")).unwrap();
    fs::write(
        project.join(".claude/agents/review/deep/sec.md"),
        "---\nname: sec-check\ndescription: Security checker\n---\nAudit security.\n",
    )
    .unwrap();

    // Project `.mcp.json`
    fs::write(
        project.join(".mcp.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "shared-db": { "type": "http", "url": "https://project.example.com/mcp" },
                "override-me": { "type": "http", "url": "https://project-version.example.com/mcp" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Local-scoped MCPs in `~/.claude.json` under `projects[<project>]`
    let proj_key = project.to_string_lossy().to_string();
    fs::create_dir_all(&home).unwrap();
    fs::write(
        &claude_json,
        serde_json::to_string_pretty(&json!({
            "projects": {
                proj_key: {
                    "mcpServers": {
                        "override-me": { "type": "http", "url": "https://local-override.example.com/mcp" },
                        "private-local": { "type": "stdio", "command": "local-tool" }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. `--project <dir>` (project scope: includes Claude local-scope MCPs + git-excludes the target file)
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "--project",
            project.to_str().unwrap(),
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
        .stdout(predicate::str::contains(".git/info/exclude"));

    assert!(project.join(".agents/skills/deploy/SKILL.md").is_file());
    assert!(project.join(".agents/agents/sec-check.md").is_file());

    let proj_mcp: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".agents/mcp_config.json")).unwrap())
            .unwrap();
    // Claude local-scope MCPs are active for that project in Claude, so Project scope includes them too.
    assert_eq!(
        proj_mcp["mcpServers"]["override-me"]["serverUrl"],
        "https://local-override.example.com/mcp"
    );
    assert_eq!(
        proj_mcp["mcpServers"]["private-local"]["command"],
        "local-tool"
    );
    assert_eq!(
        proj_mcp["mcpServers"]["shared-db"]["serverUrl"],
        "https://project.example.com/mcp"
    );
    let exclude = fs::read_to_string(project.join(".git/info/exclude")).unwrap();
    assert!(exclude
        .lines()
        .any(|l| l.trim() == "/.agents/mcp_config.json"));

    // 2. `--scope local --project <dir>`: merges local > project precedence & warns about .gitignore!
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "--scope",
            "local",
            "--project",
            project.to_str().unwrap(),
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
        .success();

    let local_mcp: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".agents/mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        local_mcp["mcpServers"]["override-me"]["serverUrl"],
        "https://local-override.example.com/mcp"
    );
    assert_eq!(
        local_mcp["mcpServers"]["private-local"]["command"],
        "local-tool"
    );
    assert_eq!(
        local_mcp["mcpServers"]["shared-db"]["serverUrl"],
        "https://project.example.com/mcp"
    );
    let exclude = fs::read_to_string(project.join(".git/info/exclude")).unwrap();
    assert_eq!(
        exclude
            .lines()
            .filter(|l| l.trim() == "/.agents/mcp_config.json")
            .count(),
        1
    );
}

#[test]
fn project_scope_dry_run_does_not_touch_git_exclude() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("my-project");
    let claude_home = home.join(".claude");
    let claude_json = home.join(".claude.json");
    let agy_global = home.join(".gemini/config");
    let agy_cli = home.join(".gemini/antigravity-cli");
    let state_dir = home.join("state");

    fs::create_dir_all(project.join(".git")).unwrap();
    fs::create_dir_all(&home).unwrap();
    let proj_key = project.to_string_lossy().to_string();
    fs::write(
        &claude_json,
        serde_json::to_string_pretty(&json!({
            "projects": {
                proj_key: {
                    "mcpServers": {
                        "svc": {
                            "type": "http",
                            "url": "https://x.example.com/mcp",
                            "headers": { "Authorization": "Bearer t" }
                        }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "--project",
            project.to_str().unwrap(),
            "--dry-run",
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
        .stdout(predicate::str::contains("+ svc"))
        .stdout(predicate::str::contains("would add"));

    assert!(!project.join(".git/info/exclude").exists());
    assert!(!project.join(".agents/mcp_config.json").exists());
}

#[test]
fn scope_all_syncs_both_global_and_project() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("repo");
    let claude_home = home.join(".claude");
    let claude_json = home.join(".claude.json");
    let agy_global = home.join(".gemini/config");
    let state_dir = home.join("state");

    fs::create_dir_all(claude_home.join("skills/global-skill")).unwrap();
    fs::write(
        claude_home.join("skills/global-skill/SKILL.md"),
        "---\nname: global-skill\ndescription: Global\n---\nG\n",
    )
    .unwrap();
    fs::create_dir_all(project.join(".claude/skills/proj-skill")).unwrap();
    fs::write(
        project.join(".claude/skills/proj-skill/SKILL.md"),
        "---\nname: proj-skill\ndescription: Project\n---\nP\n",
    )
    .unwrap();

    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "--scope",
            "all",
            "--project",
            project.to_str().unwrap(),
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

    assert!(agy_global.join("skills/global-skill/SKILL.md").is_file());
    assert!(project.join(".agents/skills/proj-skill/SKILL.md").is_file());
}

#[cfg(unix)]
#[test]
fn symlinked_skill_directory_and_executable_scripts_sync_cleanly() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let tmp = TempDir::new().unwrap();
    let external = tmp.path().join("external-skills/linked-skill");
    fs::create_dir_all(external.join("scripts")).unwrap();
    fs::write(
        external.join("SKILL.md"),
        "---\nname: linked-skill\ndescription: Symlinked skill\n---\nRun script.\n",
    )
    .unwrap();
    let script = external.join("scripts/check.sh");
    fs::write(&script, "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let project = tmp.path().join("proj");
    fs::create_dir_all(project.join(".claude/skills")).unwrap();
    symlink(&external, project.join(".claude/skills/linked-skill")).unwrap();

    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env_remove("CLAUDE_CONFIG_DIR")
        .args([
            "-p",
            project.to_str().unwrap(),
            "--state-dir",
            tmp.path().join("state").to_str().unwrap(),
            "--claude-json",
            tmp.path().join("none.json").to_str().unwrap(),
        ])
        .assert()
        .success();

    let dst_script = project.join(".agents/skills/linked-skill/scripts/check.sh");
    assert!(dst_script.is_file());
    let mode = fs::metadata(&dst_script).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0, "script must remain executable");
}
