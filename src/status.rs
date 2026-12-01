use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::adapters::plugins::{check_plugin_compatibility, PluginCompatibility};
use crate::adapters::{
    adapter_for, list_skill_dir_names, AdapterReadOptions, AdapterWriteOptions, ConfirmedOverwrites,
};
use crate::cli::{Category, SyncOptions};
use crate::error::SyncError;
use crate::fs_utils::{hash_bytes, hash_directory_with_override, is_same_path};
use crate::model::{Harness, OpenCodeSchema};
use crate::paths::PathOverrides;
use crate::state::SyncManifest;
use crate::sync::{overrides_from_options, resolve_scope_pairs};
use crate::versions::{
    probe_harness_version, resolve_effective_opencode_schema, VersionCheckResult,
    VersionCheckStatus,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    Synced,
    OutOfDate,
    Unsynced,
    ConflictNative,
    NativeOnly,
    OrphanedManaged,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusEntry {
    pub name: String,
    pub state: SyncState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowWarning {
    pub skill_name: String,
    pub shadowing_path: PathBuf,
    pub shadowed_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeStatusReport {
    pub from: Harness,
    pub to: Harness,
    pub scope: String,
    pub source_root: PathBuf,
    pub target_root: PathBuf,
    pub skills: Vec<StatusEntry>,
    pub agents: Vec<StatusEntry>,
    pub mcp: Vec<StatusEntry>,
    #[serde(default)]
    pub plugins: Vec<StatusEntry>,
    #[serde(default)]
    pub instructions: Vec<StatusEntry>,
    pub shadowed_cli_skills: Vec<ShadowWarning>,
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusReport {
    pub scopes: Vec<ScopeStatusReport>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticIssue {
    pub scope: String,
    pub category: String,
    pub severity: DiagnosticSeverity,
    pub path: Option<PathBuf>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub scopes_checked: Vec<String>,
    pub version_checks: Vec<VersionCheckResult>,
    pub issues: Vec<DiagnosticIssue>,
}

impl DoctorReport {
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == DiagnosticSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == DiagnosticSeverity::Warning)
            .count()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionsReport {
    pub opencode_schema: OpenCodeSchema,
    pub harnesses: Vec<VersionCheckResult>,
}

/// Probe installed CLI versions for all 5 harnesses against official docs minimum requirements.
pub fn run_versions(opts: &SyncOptions) -> VersionsReport {
    let harnesses = Harness::ALL
        .iter()
        .map(|&h| probe_harness_version(h, opts.opencode_schema))
        .collect();
    VersionsReport {
        opencode_schema: opts.opencode_schema,
        harnesses,
    }
}

/// Run read-only status inspection across the requested `(from -> to)` harnesses & scopes.
pub fn run_status(opts: &SyncOptions) -> Result<StatusReport, SyncError> {
    let overrides = overrides_from_options(opts);
    run_status_with_overrides(opts, &overrides)
}

pub fn run_status_with_overrides(
    opts: &SyncOptions,
    overrides: &PathOverrides,
) -> Result<StatusReport, SyncError> {
    let state_dir = overrides.resolve_state_dir()?;
    let src_adapter = adapter_for(opts.from);
    let mut reports = Vec::new();

    for &target in &opts.to {
        let dst_adapter = adapter_for(target);
        let pairs = resolve_scope_pairs(opts.from, target, opts, overrides)?;

        let effective_oc_schema = if target == Harness::Opencode {
            let probe = probe_harness_version(target, opts.opencode_schema);
            resolve_effective_opencode_schema(opts.opencode_schema, &probe).0
        } else {
            opts.opencode_schema
        };

        let write_opts = AdapterWriteOptions {
            dry_run: true,
            force: opts.force,
            prune: opts.prune,
            also_cli_skills: opts.also_cli_skills,
            agent_layout: opts.agent_layout,
            map_tools: opts.map_tools,
            bridge_sse: opts.bridge_sse,
            expand_env: opts.expand_env,
            raw_skills: opts.raw_skills,
            opencode_schema: effective_oc_schema,
            assume_empty_target: false,
            confirmed_overwrites: ConfirmedOverwrites::default(),
            require_explicit_overwrite_confirm: false,
        };

        for (src_paths, dst_paths) in pairs {
            let manifest = SyncManifest::load(&state_dir, target, &dst_paths.root_dir)?;
            let mut hints = Vec::new();
            // Claude local-scope MCPs (~/.claude.json projects[<dir>].mcpServers) are active for that
            // project in Claude, so Project/Local scopes always include them; Global stays opt-in.
            let include_local = opts.include_local_mcp || !src_paths.is_global;
            let read_opts = AdapterReadOptions {
                include_local_mcp: include_local,
                include_commands: opts.include_commands,
                include_synced_skills: opts.include_synced_skills,
                include_disabled_plugins: opts.include_disabled_plugins,
                include_builtin_plugins: opts.include_builtin_plugins,
            };

            // --- Skills ---
            let mut skills_entries = Vec::new();
            if opts.has_category(Category::Skills) {
                let loaded = src_adapter.read_skills(&src_paths, &read_opts)?;
                let shared_skills = is_same_path(&src_paths.skills_dir, &dst_paths.skills_dir);
                let target_skill_names = list_skill_dir_names(&dst_paths.skills_dir);

                for (name, skill) in &loaded.skills {
                    if shared_skills {
                        skills_entries.push(StatusEntry {
                            name: name.clone(),
                            state: SyncState::Synced,
                            note: Some("shared skills directory".to_string()),
                        });
                        continue;
                    }
                    let (rendered_bytes, _) = dst_adapter.render_skill_md(skill, &write_opts)?;
                    let desired_hash = match &skill.bundle_dir {
                        Some(dir_path) => hash_directory_with_override(
                            dir_path,
                            Some(("SKILL.md", &rendered_bytes)),
                        )?,
                        None => hash_bytes(&rendered_bytes),
                    };

                    let target_dir = dst_paths.skills_dir.join(name);
                    let is_managed = manifest.skills.contains_key(name);
                    let state = if !target_dir.exists() {
                        SyncState::Unsynced
                    } else {
                        let existing_hash = hash_directory_with_override(&target_dir, None)?;
                        let matches = existing_hash == desired_hash
                            || (skill.bundle_dir.is_none()
                                && target_dir.join("SKILL.md").is_file()
                                && fs::read(target_dir.join("SKILL.md"))
                                    .map(|b| hash_bytes(&b) == desired_hash)
                                    .unwrap_or(false));
                        if matches {
                            SyncState::Synced
                        } else if is_managed {
                            SyncState::OutOfDate
                        } else {
                            SyncState::ConflictNative
                        }
                    };
                    skills_entries.push(StatusEntry {
                        name: name.clone(),
                        state,
                        note: None,
                    });
                }

                if !shared_skills {
                    for name in target_skill_names {
                        if loaded.skills.contains_key(&name) {
                            continue;
                        }
                        let state = if manifest.skills.contains_key(&name) {
                            SyncState::OrphanedManaged
                        } else {
                            SyncState::NativeOnly
                        };
                        skills_entries.push(StatusEntry {
                            name,
                            state,
                            note: None,
                        });
                    }
                }
            }

            // --- Agents ---
            let mut agents_entries = Vec::new();
            if opts.has_category(Category::Agents) {
                let loaded = src_adapter.read_agents(&src_paths)?;
                let target_agent_names = dst_adapter.list_target_agent_names(&dst_paths);

                for (name, agent) in &loaded.agents {
                    let (target_path, desired_bytes) =
                        dst_adapter.preview_agent_target(agent, &dst_paths, &write_opts)?;
                    let desired_hash = hash_bytes(&desired_bytes);
                    let is_managed = manifest.agents.contains_key(name);

                    let state = if target_path.is_file() {
                        let existing_hash = hash_bytes(
                            &fs::read(&target_path).map_err(|e| SyncError::io(&target_path, e))?,
                        );
                        if existing_hash == desired_hash {
                            SyncState::Synced
                        } else if is_managed {
                            SyncState::OutOfDate
                        } else {
                            SyncState::ConflictNative
                        }
                    } else if target_agent_names.contains(name) {
                        if is_managed {
                            SyncState::OutOfDate
                        } else {
                            SyncState::ConflictNative
                        }
                    } else {
                        SyncState::Unsynced
                    };
                    agents_entries.push(StatusEntry {
                        name: name.clone(),
                        state,
                        note: None,
                    });
                }

                for name in target_agent_names {
                    if loaded.agents.contains_key(&name) {
                        continue;
                    }
                    let state = if manifest.agents.contains_key(&name) {
                        SyncState::OrphanedManaged
                    } else {
                        SyncState::NativeOnly
                    };
                    agents_entries.push(StatusEntry {
                        name,
                        state,
                        note: None,
                    });
                }
            }

            // --- MCP ---
            let mut mcp_entries = Vec::new();
            if opts.has_category(Category::Mcp) {
                let loaded = src_adapter.read_mcp(&src_paths, &read_opts)?;
                if src_paths.harness == Harness::Claude
                    && src_paths.is_global
                    && loaded.servers.is_empty()
                    && !include_local
                    && loaded.home_local_count > 0
                {
                    if let Some(ref home_key) = src_paths.local_project_key {
                        hints.push(format!(
                            "~/.claude.json has 0 top-level user MCP servers, but found {} local MCP server(s) under projects[\"{}\"]. Use --include-local-mcp to include them.",
                            loaded.home_local_count,
                            home_key.display()
                        ));
                    }
                }

                let target_hashes = dst_adapter.read_target_mcp_hashes(&dst_paths)?;
                for (name, srv) in &loaded.servers {
                    let preview_hash = dst_adapter.preview_mcp_hash(srv, &write_opts)?;
                    let Some(desired_hash) = preview_hash else {
                        mcp_entries.push(StatusEntry {
                            name: name.clone(),
                            state: SyncState::Unsupported,
                            note: Some(format!(
                                "transport not supported by target harness '{target}'"
                            )),
                        });
                        continue;
                    };
                    let is_managed = manifest.mcp_servers.contains_key(name);
                    let state = match target_hashes.get(name) {
                        None => SyncState::Unsynced,
                        Some(existing_hash) => {
                            if *existing_hash == desired_hash {
                                SyncState::Synced
                            } else if is_managed {
                                SyncState::OutOfDate
                            } else {
                                SyncState::ConflictNative
                            }
                        }
                    };
                    mcp_entries.push(StatusEntry {
                        name: name.clone(),
                        state,
                        note: None,
                    });
                }

                for name in target_hashes.keys() {
                    if loaded.servers.contains_key(name) {
                        continue;
                    }
                    let state = if manifest.mcp_servers.contains_key(name) {
                        SyncState::OrphanedManaged
                    } else {
                        SyncState::NativeOnly
                    };
                    mcp_entries.push(StatusEntry {
                        name: name.clone(),
                        state,
                        note: None,
                    });
                }
            }

            // --- Plugins ---
            let mut plugin_entries = Vec::new();
            if opts.has_category(Category::Plugins) {
                let loaded = src_adapter.read_plugins(&src_paths, &read_opts)?;
                let target_plugin_names = dst_adapter.list_target_plugin_names(&dst_paths);

                for (name, plugin) in &loaded.plugins {
                    if let PluginCompatibility::Incompatible { reason } =
                        check_plugin_compatibility(plugin, target)
                    {
                        plugin_entries.push(StatusEntry {
                            name: name.clone(),
                            state: SyncState::Unsupported,
                            note: Some(reason),
                        });
                        continue;
                    }
                    let is_managed = manifest.plugins.contains_key(name);
                    let inspected =
                        dst_adapter.inspect_target_plugin(plugin, &dst_paths, &write_opts)?;
                    let state = match inspected {
                        None => SyncState::Unsynced,
                        Some((_, true, _)) => SyncState::Synced,
                        Some((_, false, _)) => {
                            if is_managed {
                                SyncState::OutOfDate
                            } else {
                                SyncState::ConflictNative
                            }
                        }
                    };
                    plugin_entries.push(StatusEntry {
                        name: name.clone(),
                        state,
                        note: None,
                    });
                }

                for name in target_plugin_names {
                    if loaded.plugins.contains_key(&name) {
                        continue;
                    }
                    let state = if manifest.plugins.contains_key(&name) {
                        SyncState::OrphanedManaged
                    } else {
                        SyncState::NativeOnly
                    };
                    plugin_entries.push(StatusEntry {
                        name,
                        state,
                        note: None,
                    });
                }
            }

            // --- Instructions (`CLAUDE.md` <-> `AGENTS.md`) ---
            let mut instructions_entries = Vec::new();
            if opts.has_category(Category::Instructions) {
                let loaded = src_adapter.read_instructions(&src_paths)?;
                let dst_file = &dst_paths.instructions_file;
                let dst_name = dst_file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("AGENTS.md")
                    .to_string();

                for (src_name, instr) in &loaded.instructions {
                    let display_name = if src_name == &dst_name {
                        dst_name.clone()
                    } else {
                        format!("{src_name} -> {dst_name}")
                    };
                    if is_same_path(&instr.source_path, dst_file) {
                        instructions_entries.push(StatusEntry {
                            name: display_name,
                            state: SyncState::Synced,
                            note: Some("shared instructions file".to_string()),
                        });
                        continue;
                    }
                    let is_managed = manifest.instructions.contains_key(&dst_name);
                    let state = if !dst_file.is_file() {
                        SyncState::Unsynced
                    } else {
                        let desired_hash = hash_bytes(instr.content.as_bytes());
                        let existing_hash = hash_bytes(
                            &fs::read(dst_file).map_err(|e| SyncError::io(dst_file, e))?,
                        );
                        if existing_hash == desired_hash {
                            SyncState::Synced
                        } else if is_managed {
                            SyncState::OutOfDate
                        } else {
                            SyncState::ConflictNative
                        }
                    };
                    instructions_entries.push(StatusEntry {
                        name: display_name,
                        state,
                        note: None,
                    });
                }

                if loaded.instructions.is_empty()
                    && dst_file.is_file()
                    && !is_same_path(&src_paths.instructions_file, dst_file)
                {
                    let state = if manifest.instructions.contains_key(&dst_name) {
                        SyncState::OrphanedManaged
                    } else {
                        SyncState::NativeOnly
                    };
                    instructions_entries.push(StatusEntry {
                        name: dst_name,
                        state,
                        note: None,
                    });
                }
            }

            // --- AGY CLI Skill Shadowing Check (Global scope when targeting AGY) ---
            let mut shadowed_cli_skills = Vec::new();
            if dst_paths.harness == Harness::Agy && dst_paths.is_global {
                let global_skills = list_skill_dir_names(&dst_paths.skills_dir);
                let mut src_skill_names = BTreeSet::new();
                if let Ok(loaded) = src_adapter.read_skills(&src_paths, &read_opts) {
                    src_skill_names.extend(loaded.skills.keys().cloned());
                }
                let watched: BTreeSet<String> =
                    global_skills.union(&src_skill_names).cloned().collect();

                for cli_dir in [
                    dst_paths.cli_skills_dir.as_deref(),
                    dst_paths.shared_gemini_skills_dir.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    for sname in list_skill_dir_names(cli_dir) {
                        if watched.contains(&sname) {
                            shadowed_cli_skills.push(ShadowWarning {
                                skill_name: sname.clone(),
                                shadowing_path: cli_dir.join(&sname),
                                shadowed_path: dst_paths.skills_dir.join(&sname),
                            });
                        }
                    }
                }
            }

            reports.push(ScopeStatusReport {
                from: opts.from,
                to: target,
                scope: src_paths.scope_label,
                source_root: src_paths.root_dir,
                target_root: dst_paths.root_dir,
                skills: skills_entries,
                agents: agents_entries,
                mcp: mcp_entries,
                plugins: plugin_entries,
                instructions: instructions_entries,
                shadowed_cli_skills,
                hints,
            });
        }
    }

    Ok(StatusReport { scopes: reports })
}

/// Validate source & target configs and installed harness CLI versions.
pub fn run_doctor(opts: &SyncOptions) -> Result<DoctorReport, SyncError> {
    let overrides = overrides_from_options(opts);
    run_doctor_with_overrides(opts, &overrides)
}

pub fn run_doctor_with_overrides(
    opts: &SyncOptions,
    overrides: &PathOverrides,
) -> Result<DoctorReport, SyncError> {
    let mut scopes_checked = Vec::new();
    let mut version_checks = Vec::new();
    let mut issues = Vec::new();

    // 1. Version checks for involved harnesses (unless --skip-version-check)
    if !opts.skip_version_check {
        let mut checked_harnesses = BTreeSet::new();
        checked_harnesses.insert(opts.from);
        for &t in &opts.to {
            checked_harnesses.insert(t);
        }
        for h in checked_harnesses {
            let check = probe_harness_version(h, opts.opencode_schema);
            match check.status {
                VersionCheckStatus::Outdated => {
                    let det = check
                        .detected_version
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    issues.push(DiagnosticIssue {
                        scope: "version".to_string(),
                        category: h.id().to_string(),
                        severity: DiagnosticSeverity::Error,
                        path: None,
                        message: format!(
                            "{} ({}) version {det} is below official minimum {} (see {})",
                            h.display_name(),
                            check.binary_name,
                            check.required_version,
                            check.docs_url
                        ),
                    });
                }
                VersionCheckStatus::NotFound if opts.strict_version => {
                    issues.push(DiagnosticIssue {
                        scope: "version".to_string(),
                        category: h.id().to_string(),
                        severity: DiagnosticSeverity::Error,
                        path: None,
                        message: format!(
                            "{} binary '{}' not found on PATH (minimum required: {})",
                            h.display_name(),
                            check.binary_name,
                            check.required_version
                        ),
                    });
                }
                _ => {}
            }
            version_checks.push(check);
        }
    }

    // 2. Config validation on source and target harnesses
    let src_adapter = adapter_for(opts.from);
    for &target in &opts.to {
        let dst_adapter = adapter_for(target);
        let pairs = resolve_scope_pairs(opts.from, target, opts, overrides)?;
        for (src_paths, dst_paths) in pairs {
            let label = format!("{} ({}->{})", src_paths.scope_label, opts.from, target);
            if !scopes_checked.contains(&label) {
                scopes_checked.push(label);
            }
            // Claude local-scope MCPs (~/.claude.json projects[<dir>].mcpServers) are active for that
            // project in Claude, so Project/Local scopes always include them; Global stays opt-in.
            let include_local = opts.include_local_mcp || !src_paths.is_global;
            let read_opts = AdapterReadOptions {
                include_local_mcp: include_local,
                include_commands: opts.include_commands,
                include_synced_skills: opts.include_synced_skills,
                include_disabled_plugins: opts.include_disabled_plugins,
                include_builtin_plugins: opts.include_builtin_plugins,
            };
            src_adapter.doctor_validate(&src_paths, &read_opts, &mut issues)?;
            dst_adapter.doctor_validate(&dst_paths, &read_opts, &mut issues)?;
        }
    }

    Ok(DoctorReport {
        scopes_checked,
        version_checks,
        issues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{CommonArgs, SyncFlags};
    use tempfile::TempDir;

    #[test]
    fn status_detects_cli_skill_shadowing() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let agy_global = home.join(".gemini/config");
        let agy_cli = home.join(".gemini/antigravity-cli");

        fs::create_dir_all(agy_global.join("skills/tdd")).unwrap();
        fs::write(
            agy_global.join("skills/tdd/SKILL.md"),
            "---\nname: tdd\ndescription: TDD\n---\nBody\n",
        )
        .unwrap();
        fs::create_dir_all(agy_cli.join("skills/tdd")).unwrap();
        fs::write(
            agy_cli.join("skills/tdd/SKILL.md"),
            "---\nname: tdd\ndescription: CLI TDD\n---\nBody\n",
        )
        .unwrap();

        let overrides = PathOverrides {
            home_dir: Some(home.clone()),
            claude_home: Some(home.join(".claude")),
            claude_json: Some(home.join(".claude.json")),
            agy_global_dir: Some(agy_global),
            agy_cli_dir: Some(agy_cli),
            state_dir: Some(home.join("state")),
            ..Default::default()
        };
        let opts = SyncOptions::from_args(
            &CommonArgs {
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags::default(),
        );
        let status = run_status_with_overrides(&opts, &overrides).unwrap();
        assert_eq!(status.scopes[0].shadowed_cli_skills.len(), 1);
        assert_eq!(status.scopes[0].shadowed_cli_skills[0].skill_name, "tdd");
    }

    #[test]
    fn doctor_flags_invalid_agent_yaml_and_invalid_name() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let claude_home = home.join(".claude");
        fs::create_dir_all(claude_home.join("agents")).unwrap();
        fs::write(
            claude_home.join("agents/broken.md"),
            "---\nname: [invalid\n---\nBody\n",
        )
        .unwrap();
        fs::write(
            claude_home.join("agents/badname.md"),
            "---\nname: -bad\ndescription: Bad name\n---\nBody\n",
        )
        .unwrap();

        let overrides = PathOverrides {
            home_dir: Some(home.clone()),
            claude_home: Some(claude_home),
            claude_json: Some(home.join(".claude.json")),
            agy_global_dir: Some(home.join(".gemini/config")),
            agy_cli_dir: Some(home.join(".gemini/antigravity-cli")),
            state_dir: Some(home.join("state")),
            ..Default::default()
        };
        let opts = SyncOptions::from_args(
            &CommonArgs {
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags::default(),
        );
        let doc = run_doctor_with_overrides(&opts, &overrides).unwrap();
        assert_eq!(doc.error_count(), 2);
    }
}
