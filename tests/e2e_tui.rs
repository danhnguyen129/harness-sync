use std::fs;

use predicates::prelude::*;
use tempfile::TempDir;

#[test]
fn tui_subcommand_help_and_non_tty_guard_work_cleanly() {
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .args(["tui", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Launch the interactive TUI"))
        .stdout(predicate::str::contains("--clean"))
        .stdout(predicate::str::contains("--from"));

    // Running `harness-sync tui` in a non-TTY (piped subprocess) must exit cleanly with a clear error
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .arg("tui")
        .write_stdin("")
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal (TTY)"));
}

#[test]
fn bare_non_tty_invocation_with_env_overrides_keeps_cli_sync_working() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let claude_home = root.join(".claude");
    let agy_global = root.join(".gemini/config");
    let state_dir = root.join("state");

    fs::create_dir_all(claude_home.join("skills/cli-skill")).unwrap();
    fs::write(
        claude_home.join("skills/cli-skill/SKILL.md"),
        "---\nname: cli-skill\ndescription: Works in non-TTY CLI\n---\nHello\n",
    )
    .unwrap();

    // Non-TTY invocation with flags runs non-interactive sync as before
    assert_cmd::cargo::cargo_bin_cmd!("harness-sync")
        .env("HOME", root)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("HARNESS_SYNC_STATE_DIR")
        .args([
            "--skip-version-check",
            "--claude-home",
            claude_home.to_str().unwrap(),
            "--agy-global-dir",
            agy_global.to_str().unwrap(),
            "--state-dir",
            state_dir.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Skills: +1 created"));

    assert!(agy_global.join("skills/cli-skill/SKILL.md").is_file());
}
