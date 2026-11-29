#[cfg(unix)]
mod unix_version_tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use predicates::prelude::*;
    use serde_json::Value;
    use tempfile::TempDir;

    fn write_stub_binary(dir: &Path, name: &str, version_output: &str) {
        let p = dir.join(name);
        let script = format!("#!/bin/sh\necho '{}'\n", version_output);
        fs::write(&p, script).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn versions_subcommand_reports_all_five_harnesses_and_json() {
        let bin_dir = TempDir::new().unwrap();
        write_stub_binary(bin_dir.path(), "claude", "2.1.332 (Claude Code)");
        write_stub_binary(bin_dir.path(), "agy", "1.5.20");
        write_stub_binary(bin_dir.path(), "codex", "codex-cli 0.151.0");
        write_stub_binary(bin_dir.path(), "pi", "1.5.0");
        write_stub_binary(bin_dir.path(), "opencode", "1.4.1");

        // Human table output
        assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", bin_dir.path())
            .arg("versions")
            .assert()
            .success()
            .stdout(predicate::str::contains("2.1.332"))
            .stdout(predicate::str::contains("0.151.0"))
            .stdout(predicate::str::contains("1.4.1"))
            .stdout(predicate::str::contains("[OUTDATED]"));

        // JSON output
        let out = assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", bin_dir.path())
            .args(["versions", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let val: Value = serde_json::from_slice(&out).unwrap();
        let harnesses = val["harnesses"].as_array().unwrap();
        assert_eq!(harnesses.len(), 5);
        let oc = harnesses
            .iter()
            .find(|h| h["harness"] == "opencode")
            .unwrap();
        assert_eq!(oc["status"], "outdated");
        assert_eq!(oc["required_version"]["major"], 2);
    }

    #[test]
    fn enforces_opencode_v2_version_and_allows_v1_auto_or_skip() {
        let tmp = TempDir::new().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        write_stub_binary(&bin_dir, "claude", "2.1.332 (Claude Code)");
        write_stub_binary(&bin_dir, "opencode", "1.4.1");

        let claude_home = tmp.path().join(".claude");
        let claude_json = tmp.path().join(".claude.json");
        let oc_dir = tmp.path().join(".config/opencode");
        let state_dir = tmp.path().join("state");

        fs::create_dir_all(&claude_home).unwrap();
        fs::write(
            &claude_json,
            r#"{"mcpServers": {"s1": {"type": "http", "url": "https://example.com/mcp"}}}"#,
        )
        .unwrap();

        // 1. Default V2 schema blocks on opencode 1.4.1 < 2.0.0 with actionable guidance!
        assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", &bin_dir)
            .env_remove("CLAUDE_CONFIG_DIR")
            .args([
                "--from",
                "claude",
                "--to",
                "opencode",
                "--claude-home",
                claude_home.to_str().unwrap(),
                "--claude-json",
                claude_json.to_str().unwrap(),
                "--opencode-config-dir",
                oc_dir.to_str().unwrap(),
                "--state-dir",
                state_dir.to_str().unwrap(),
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("1.4.1"))
            .stderr(predicate::str::contains("2.0.0"))
            .stderr(predicate::str::contains("--opencode-schema v1"))
            .stderr(predicate::str::contains("opencode.ai/docs/migrate-v1/"));

        assert!(!oc_dir.join("opencode.json").exists());

        // 2. `--opencode-schema auto` detects 1.4.1 -> switches to V1 and succeeds!
        assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", &bin_dir)
            .env_remove("CLAUDE_CONFIG_DIR")
            .args([
                "--from",
                "claude",
                "--to",
                "opencode",
                "--opencode-schema",
                "auto",
                "--claude-home",
                claude_home.to_str().unwrap(),
                "--claude-json",
                claude_json.to_str().unwrap(),
                "--opencode-config-dir",
                oc_dir.to_str().unwrap(),
                "--state-dir",
                state_dir.to_str().unwrap(),
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("selected V1 legacy schema"));

        let v1_written: Value =
            serde_json::from_str(&fs::read_to_string(oc_dir.join("opencode.json")).unwrap())
                .unwrap();
        assert_eq!(v1_written["mcp"]["s1"]["type"], "remote");

        // 3. Upgraded opencode 2.1.0 passes default V2 check!
        write_stub_binary(&bin_dir, "opencode", "2.1.0");
        let oc_dir_v2 = tmp.path().join(".config/opencode-v2");
        assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", &bin_dir)
            .env_remove("CLAUDE_CONFIG_DIR")
            .args([
                "--from",
                "claude",
                "--to",
                "opencode",
                "--claude-home",
                claude_home.to_str().unwrap(),
                "--claude-json",
                claude_json.to_str().unwrap(),
                "--opencode-config-dir",
                oc_dir_v2.to_str().unwrap(),
                "--state-dir",
                state_dir.to_str().unwrap(),
            ])
            .assert()
            .success();
        let v2_written: Value =
            serde_json::from_str(&fs::read_to_string(oc_dir_v2.join("opencode.json")).unwrap())
                .unwrap();
        assert_eq!(v2_written["mcp"]["servers"]["s1"]["type"], "remote");
    }

    #[test]
    fn enforces_pi_codex_min_versions_and_strict_missing_binary() {
        let tmp = TempDir::new().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        write_stub_binary(&bin_dir, "claude", "2.1.332 (Claude Code)");
        write_stub_binary(&bin_dir, "pi", "0.90.0");

        let claude_home = tmp.path().join(".claude");
        let claude_json = tmp.path().join(".claude.json");
        let pi_dir = tmp.path().join(".pi/agent");
        let codex_home = tmp.path().join(".codex");
        let codex_skills = tmp.path().join(".agents/skills");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&claude_home).unwrap();
        fs::write(&claude_json, "{}").unwrap();

        // Outdated Pi 0.90.0 < 1.0.1 fails
        assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", &bin_dir)
            .env_remove("CLAUDE_CONFIG_DIR")
            .args([
                "--from",
                "claude",
                "--to",
                "pi",
                "--claude-home",
                claude_home.to_str().unwrap(),
                "--claude-json",
                claude_json.to_str().unwrap(),
                "--pi-agent-dir",
                pi_dir.to_str().unwrap(),
                "--state-dir",
                state_dir.to_str().unwrap(),
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("0.90.0"))
            .stderr(predicate::str::contains("1.0.1"));

        // Missing `codex` binary warns by default, fails under `--strict-version`
        assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", &bin_dir)
            .env_remove("CLAUDE_CONFIG_DIR")
            .args([
                "--from",
                "claude",
                "--to",
                "codex",
                "--claude-home",
                claude_home.to_str().unwrap(),
                "--claude-json",
                claude_json.to_str().unwrap(),
                "--codex-home",
                codex_home.to_str().unwrap(),
                "--codex-skills-dir",
                codex_skills.to_str().unwrap(),
                "--state-dir",
                state_dir.to_str().unwrap(),
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains("not found on PATH"));

        assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
            .env("PATH", &bin_dir)
            .env_remove("CLAUDE_CONFIG_DIR")
            .args([
                "--from",
                "claude",
                "--to",
                "codex",
                "--strict-version",
                "--claude-home",
                claude_home.to_str().unwrap(),
                "--claude-json",
                claude_json.to_str().unwrap(),
                "--codex-home",
                codex_home.to_str().unwrap(),
                "--codex-skills-dir",
                codex_skills.to_str().unwrap(),
                "--state-dir",
                state_dir.to_str().unwrap(),
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("not found on PATH"));
    }
}
