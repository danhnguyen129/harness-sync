use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::adapters::plugins::ReadPluginsResult;
use crate::adapters::{
    adapter_for, apply_skills_sync, execute_scope_clean, inspect_scope_clean_plan,
    AdapterReadOptions, AdapterWriteOptions, HarnessCleanPlan, ReadAgentsResult, ReadMcpResult,
    ReadSkillsResult, ScopeCleanPlan, ScopeCleanReport,
};
use crate::cli::{Category, Scope, SyncOptions};
use crate::error::SyncError;
use crate::fs_utils::{ensure_git_info_exclude, GitExcludeOutcome};
use crate::model::{CanonicalMcpTransport, CategoryReport, Harness, OpenCodeSchema};
use crate::paths::{resolve_harness_global, resolve_harness_project, HarnessPaths, PathOverrides};
use crate::state::SyncManifest;
use crate::versions::{
    enforce_version_check, probe_harness_version, resolve_effective_opencode_schema,
    VersionCheckResult,
};

fn is_false(v: &bool) -> bool {
    !*v
}

/// Report for one synced `(from -> to, scope)` run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeSyncReport {
    pub from: Harness,
    pub to: Harness,
    pub scope: String,
    pub source_root: PathBuf,
    pub target_root: PathBuf,
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleaned: Option<ScopeCleanReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<CategoryReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<CategoryReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp: Option<CategoryReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<CategoryReport>,
    pub warnings: Vec<String>,
}

/// Top-level sync report across all target harnesses and scopes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub from: Harness,
    pub to: Vec<Harness>,
    pub dry_run: bool,
    pub version_checks: Vec<VersionCheckResult>,
    pub scopes: Vec<ScopeSyncReport>,
}

impl SyncReport {
    pub fn total_warnings(&self) -> usize {
        self.scopes
            .iter()
            .map(|s| {
                s.warnings.len()
                    + s.skills.as_ref().map_or(0, |c| c.warnings.len())
                    + s.agents.as_ref().map_or(0, |c| c.warnings.len())
                    + s.mcp.as_ref().map_or(0, |c| c.warnings.len())
                    + s.plugins.as_ref().map_or(0, |c| c.warnings.len())
            })
            .sum()
    }
}

/// Build `PathOverrides` from `SyncOptions`.
pub fn overrides_from_options(opts: &SyncOptions) -> PathOverrides {
    PathOverrides {
        home_dir: None,
        claude_home: opts.claude_home.clone(),
        claude_json: opts.claude_json.clone(),
        agy_global_dir: opts.agy_global_dir.clone(),
        agy_cli_dir: opts.agy_cli_dir.clone(),
        codex_home: opts.codex_home.clone(),
        codex_skills_dir: opts.codex_skills_dir.clone(),
        pi_agent_dir: opts.pi_agent_dir.clone(),
        opencode_config_dir: opts.opencode_config_dir.clone(),
        state_dir: opts.state_dir.clone(),
    }
}

/// Resolve the ordered `(source_paths, target_paths)` pairs for one `(from -> to)` link.
pub fn resolve_scope_pairs(
    from: Harness,
    to: Harness,
    opts: &SyncOptions,
    overrides: &PathOverrides,
) -> Result<Vec<(HarnessPaths, HarnessPaths)>, SyncError> {
    match opts.scope {
        Scope::Global => Ok(vec![(
            resolve_harness_global(from, overrides)?,
            resolve_harness_global(to, overrides)?,
        )]),
        Scope::Project => Ok(vec![(
            resolve_harness_project(from, opts.project_dir.as_deref(), "project", overrides)?,
            resolve_harness_project(to, opts.project_dir.as_deref(), "project", overrides)?,
        )]),
        Scope::Local => Ok(vec![(
            resolve_harness_project(from, opts.project_dir.as_deref(), "local", overrides)?,
            resolve_harness_project(to, opts.project_dir.as_deref(), "local", overrides)?,
        )]),
        Scope::All => Ok(vec![
            (
                resolve_harness_global(from, overrides)?,
                resolve_harness_global(to, overrides)?,
            ),
            (
                resolve_harness_project(from, opts.project_dir.as_deref(), "project", overrides)?,
                resolve_harness_project(to, opts.project_dir.as_deref(), "project", overrides)?,
            ),
        ]),
    }
}

/// Parse a `[y/N]` confirmation response. Only `"y"` or `"yes"` (case-insensitive) confirms.
pub fn parse_confirm_response(input: &str) -> bool {
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Interactive `[y/N]` confirmation prompt printed to `stderr` and read from `stdin`.
pub fn interactive_confirm_clean(plan: &HarnessCleanPlan) -> Result<bool, SyncError> {
    let notice = crate::output::format_clean_confirm_notice(plan);
    {
        let mut stderr = io::stderr().lock();
        write!(stderr, "{notice}")
            .and_then(|_| stderr.flush())
            .map_err(|e| SyncError::io("<stderr>", e))?;
    }

    let mut input = String::new();
    let bytes = io::stdin()
        .read_line(&mut input)
        .map_err(|e| SyncError::io("<stdin>", e))?;
    if bytes == 0 {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(
            stderr,
            "\n  -> Skipped {} (no input / EOF; default is No. Pass -y/--yes for non-interactive use).",
            plan.harness
        );
        return Ok(false);
    }

    let confirmed = parse_confirm_response(&input);
    if !confirmed {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "  -> Skipped {} (cancelled by user).", plan.harness);
    }
    Ok(confirmed)
}

struct PreparedScope {
    src_paths: HarnessPaths,
    dst_paths: HarnessPaths,
    include_local: bool,
    loaded_skills: Option<ReadSkillsResult>,
    loaded_agents: Option<ReadAgentsResult>,
    loaded_mcp: Option<ReadMcpResult>,
    loaded_plugins: Option<ReadPluginsResult>,
}

/// Execute the sync operation across all selected target harnesses, scopes, and categories.
pub fn run_sync(opts: &SyncOptions) -> Result<SyncReport, SyncError> {
    let overrides = overrides_from_options(opts);
    run_sync_with_confirm(opts, &overrides, interactive_confirm_clean)
}

pub fn run_sync_with_overrides(
    opts: &SyncOptions,
    overrides: &PathOverrides,
) -> Result<SyncReport, SyncError> {
    run_sync_with_confirm(opts, overrides, |_plan| Ok(false))
}

pub fn run_sync_with_confirm<F>(
    opts: &SyncOptions,
    overrides: &PathOverrides,
    mut confirm_fn: F,
) -> Result<SyncReport, SyncError>
where
    F: FnMut(&HarnessCleanPlan) -> Result<bool, SyncError>,
{
    if opts.to.is_empty() {
        return Err(SyncError::InvalidArgument(
            "at least one target harness must be specified via --to".to_string(),
        ));
    }
    if opts.to.contains(&opts.from) {
        return Err(SyncError::InvalidArgument(format!(
            "source harness '{}' and target harness '{}' cannot be the same",
            opts.from, opts.from
        )));
    }

    let state_dir = overrides.resolve_state_dir()?;
    let mut version_checks = Vec::new();
    let mut global_version_warnings: Vec<String> = Vec::new();

    // 1. Check source harness version
    let src_schema = if opts.from == Harness::Opencode {
        // Reader supports both OpenCode V1 and V2 configs seamlessly
        OpenCodeSchema::V1
    } else {
        opts.opencode_schema
    };
    let src_ver = probe_harness_version(opts.from, src_schema);
    if let Some(w) = enforce_version_check(
        &src_ver,
        "source",
        opts.strict_version,
        opts.skip_version_check,
    )? {
        global_version_warnings.push(w);
    }
    version_checks.push(src_ver);

    let src_adapter = adapter_for(opts.from);
    let mut scope_reports = Vec::new();

    for &target in &opts.to {
        // 2. Check target harness version (and resolve `--opencode-schema auto`)
        let mut effective_oc_schema = opts.opencode_schema;
        let mut target_version_warnings = global_version_warnings.clone();

        if target == Harness::Opencode {
            let initial_probe = probe_harness_version(target, opts.opencode_schema);
            let (resolved_schema, auto_note) =
                resolve_effective_opencode_schema(opts.opencode_schema, &initial_probe);
            effective_oc_schema = resolved_schema;
            if let Some(note) = auto_note {
                target_version_warnings.push(note);
            }
            let final_probe = if resolved_schema != opts.opencode_schema {
                probe_harness_version(target, resolved_schema)
            } else {
                initial_probe
            };
            if let Some(w) = enforce_version_check(
                &final_probe,
                "target",
                opts.strict_version,
                opts.skip_version_check,
            )? {
                target_version_warnings.push(w);
            }
            version_checks.push(final_probe);
        } else {
            let tgt_ver = probe_harness_version(target, opts.opencode_schema);
            if let Some(w) = enforce_version_check(
                &tgt_ver,
                "target",
                opts.strict_version,
                opts.skip_version_check,
            )? {
                target_version_warnings.push(w);
            }
            version_checks.push(tgt_ver);
        }

        let dst_adapter = adapter_for(target);
        let scope_pairs = resolve_scope_pairs(opts.from, target, opts, overrides)?;

        // 3. Pre-read all selected source configs BEFORE prompting or cleaning target
        let mut prepared_scopes = Vec::with_capacity(scope_pairs.len());
        for (src_paths, dst_paths) in scope_pairs {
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
            let mut loaded_skills = if opts.has_category(Category::Skills) {
                Some(src_adapter.read_skills(&src_paths, &read_opts)?)
            } else {
                None
            };
            if let (Some(ref mut loaded), Some(ref allowed)) =
                (&mut loaded_skills, &opts.selected_items.skills)
            {
                loaded.skills.retain(|k, _| allowed.contains(k));
            }

            let mut loaded_agents = if opts.has_category(Category::Agents) {
                Some(src_adapter.read_agents(&src_paths)?)
            } else {
                None
            };
            if let (Some(ref mut loaded), Some(ref allowed)) =
                (&mut loaded_agents, &opts.selected_items.agents)
            {
                loaded.agents.retain(|k, _| allowed.contains(k));
            }

            let mut loaded_mcp = if opts.has_category(Category::Mcp) {
                Some(src_adapter.read_mcp(&src_paths, &read_opts)?)
            } else {
                None
            };
            if let (Some(ref mut loaded), Some(ref allowed)) =
                (&mut loaded_mcp, &opts.selected_items.mcp)
            {
                loaded.servers.retain(|k, _| allowed.contains(k));
            }

            let mut loaded_plugins = if opts.has_category(Category::Plugins) {
                Some(src_adapter.read_plugins(&src_paths, &read_opts)?)
            } else {
                None
            };
            if let (Some(ref mut loaded), Some(ref allowed)) =
                (&mut loaded_plugins, &opts.selected_items.plugins)
            {
                loaded.plugins.retain(|k, _| allowed.contains(k));
            }
            prepared_scopes.push(PreparedScope {
                src_paths,
                dst_paths,
                include_local,
                loaded_skills,
                loaded_agents,
                loaded_mcp,
                loaded_plugins,
            });
        }

        // 4. Optional `--clean` inspection + per-harness `[y/N]` confirmation notice
        let clean_plans: Option<Vec<ScopeCleanPlan>> = if opts.clean {
            let mut plans = Vec::with_capacity(prepared_scopes.len());
            for ps in &prepared_scopes {
                plans.push(inspect_scope_clean_plan(
                    &ps.src_paths,
                    &ps.dst_paths,
                    dst_adapter.as_ref(),
                    &opts.categories,
                    opts.include_synced_skills,
                    opts.also_cli_skills,
                    opts.include_builtin_plugins,
                )?);
            }
            let confirmed = if opts.dry_run || opts.yes {
                true
            } else {
                let harness_plan = HarnessCleanPlan {
                    harness: target,
                    scopes: plans.clone(),
                };
                confirm_fn(&harness_plan)?
            };
            if !confirmed {
                for ps in prepared_scopes {
                    let mut warnings = target_version_warnings.clone();
                    warnings.push(
                        "Cancelled by user at confirmation prompt; no configs were removed or synced."
                            .to_string(),
                    );
                    scope_reports.push(ScopeSyncReport {
                        from: opts.from,
                        to: target,
                        scope: ps.src_paths.scope_label,
                        source_root: ps.src_paths.root_dir,
                        target_root: ps.dst_paths.root_dir,
                        dry_run: opts.dry_run,
                        cancelled: true,
                        cleaned: None,
                        skills: None,
                        agents: None,
                        mcp: None,
                        plugins: None,
                        warnings,
                    });
                }
                continue;
            }
            Some(plans)
        } else {
            None
        };

        let write_opts = AdapterWriteOptions {
            dry_run: opts.dry_run,
            force: opts.force,
            prune: opts.prune,
            also_cli_skills: opts.also_cli_skills,
            agent_layout: opts.agent_layout,
            map_tools: opts.map_tools,
            bridge_sse: opts.bridge_sse,
            expand_env: opts.expand_env,
            raw_skills: opts.raw_skills,
            opencode_schema: effective_oc_schema,
            assume_empty_target: opts.dry_run && opts.clean,
        };

        for (idx, ps) in prepared_scopes.into_iter().enumerate() {
            let mut manifest = SyncManifest::load(&state_dir, target, &ps.dst_paths.root_dir)?;
            let mut scope_warnings = target_version_warnings.clone();

            let cleaned_report = if let Some(ref plans) = clean_plans {
                let clean_rep = execute_scope_clean(
                    &plans[idx],
                    &ps.dst_paths,
                    dst_adapter.as_ref(),
                    &mut manifest,
                    opts.include_builtin_plugins,
                    opts.dry_run,
                )?;
                scope_warnings.extend(clean_rep.warnings.clone());
                Some(clean_rep)
            } else {
                None
            };

            let skills_report = if let Some(loaded) = ps.loaded_skills {
                let mut rep = apply_skills_sync(
                    &loaded.skills,
                    &ps.src_paths,
                    &ps.dst_paths,
                    dst_adapter.as_ref(),
                    &mut manifest,
                    &write_opts,
                )?;
                let mut combined = loaded.warnings;
                combined.append(&mut rep.warnings);
                rep.warnings = combined;
                Some(rep)
            } else {
                None
            };

            let agents_report = if let Some(loaded) = ps.loaded_agents {
                let mut rep = dst_adapter.write_agents(
                    &loaded.agents,
                    &ps.dst_paths,
                    &mut manifest,
                    &write_opts,
                )?;
                let mut combined = loaded.warnings;
                combined.append(&mut rep.warnings);
                rep.warnings = combined;
                Some(rep)
            } else {
                None
            };

            let mcp_report = if let Some(loaded) = ps.loaded_mcp {
                let mut rep = dst_adapter.write_mcp(
                    &loaded.servers,
                    &ps.dst_paths,
                    &mut manifest,
                    &write_opts,
                )?;
                let mut combined = loaded.warnings;
                // Helpful hint when Claude global top-level mcpServers is empty but projects[$HOME] has servers
                if ps.src_paths.harness == Harness::Claude
                    && ps.src_paths.is_global
                    && loaded.servers.is_empty()
                    && !ps.include_local
                    && loaded.home_local_count > 0
                {
                    if let Some(ref home_key) = ps.src_paths.local_project_key {
                        combined.push(format!(
                            "Global ~/.claude.json has 0 top-level user MCP servers, but found {} local MCP server(s) under projects[\"{}\"]. Re-run with --include-local-mcp to include them.",
                            loaded.home_local_count,
                            home_key.display()
                        ));
                    }
                }
                combined.append(&mut rep.warnings);
                rep.warnings = combined;

                // Security check: warn if local-scoped MCPs were synced into a non-gitignored workspace config
                if loaded.used_local_scope && !ps.dst_paths.is_global {
                    if let Some(ref ws_root) = ps.dst_paths.workspace_root {
                        if let Ok(rel) = ps.dst_paths.mcp_file.strip_prefix(ws_root) {
                            let rel_str = rel.to_string_lossy().replace('\\', "/");
                            match ensure_git_info_exclude(ws_root, &rel_str, opts.dry_run)? {
                                GitExcludeOutcome::AlreadyIgnored => {}
                                GitExcludeOutcome::Added => scope_warnings.push(format!(
                                    "Security: Claude local-scope MCP server(s) synced into {rel_str}; added `/{rel_str}` to .git/info/exclude (local-only ignore, never committed) so personal tokens are not committed."
                                )),
                                GitExcludeOutcome::WouldAdd => scope_warnings.push(format!(
                                    "Security: would add `/{rel_str}` to .git/info/exclude (local-only ignore) because Claude local-scope MCP server(s) may contain personal tokens."
                                )),
                                GitExcludeOutcome::NoGitDir => {
                                    if ws_root.join(".git").exists() {
                                        scope_warnings.push(format!(
                                            "Security notice: local-scoped MCP server(s) synced into {rel_str}, which is not listed in .gitignore. Consider adding `{rel_str}` to .gitignore so personal tokens are not committed."
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }

                Some(rep)
            } else {
                None
            };

            let plugins_report = if let Some(loaded) = ps.loaded_plugins {
                let mut rep = dst_adapter.write_plugins(
                    &loaded.plugins,
                    &ps.src_paths,
                    &ps.dst_paths,
                    &mut manifest,
                    &write_opts,
                )?;
                let mut combined = loaded.warnings;
                combined.append(&mut rep.warnings);
                rep.warnings = combined;
                Some(rep)
            } else {
                None
            };

            if !opts.dry_run {
                manifest.save(&state_dir)?;
            }

            scope_reports.push(ScopeSyncReport {
                from: opts.from,
                to: target,
                scope: ps.src_paths.scope_label,
                source_root: ps.src_paths.root_dir,
                target_root: ps.dst_paths.root_dir,
                dry_run: opts.dry_run,
                cancelled: false,
                cleaned: cleaned_report,
                skills: skills_report,
                agents: agents_report,
                mcp: mcp_report,
                plugins: plugins_report,
                warnings: scope_warnings,
            });
        }
    }

    Ok(SyncReport {
        from: opts.from,
        to: opts.to.clone(),
        dry_run: opts.dry_run,
        version_checks,
        scopes: scope_reports,
    })
}

/// Summary of one discovered item from a source harness (for interactive TUI ticking).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSourceItem {
    pub name: String,
    pub detail: String,
}

/// All items discovered in a source harness across the active scope(s) for interactive TUI selection.
#[derive(Debug, Clone, Default)]
pub struct DiscoveredSourceInventory {
    pub source_root: PathBuf,
    pub skills: Vec<DiscoveredSourceItem>,
    pub agents: Vec<DiscoveredSourceItem>,
    pub mcp: Vec<DiscoveredSourceItem>,
    pub plugins: Vec<DiscoveredSourceItem>,
    pub warnings: Vec<String>,
    pub home_local_mcp_hint: Option<String>,
}

fn truncate_inline(s: &str, max_chars: usize) -> String {
    let single = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

/// Discover all skills, agents, MCP servers, and installed plugins in the source harness
/// for the configured scope and read flags (used by the interactive TUI checklist).
pub fn discover_source_inventory(
    opts: &SyncOptions,
    overrides: &PathOverrides,
) -> Result<DiscoveredSourceInventory, SyncError> {
    let src_scopes: Vec<HarnessPaths> = match opts.scope {
        Scope::Global => vec![resolve_harness_global(opts.from, overrides)?],
        Scope::Project => vec![resolve_harness_project(
            opts.from,
            opts.project_dir.as_deref(),
            "project",
            overrides,
        )?],
        Scope::Local => vec![resolve_harness_project(
            opts.from,
            opts.project_dir.as_deref(),
            "local",
            overrides,
        )?],
        Scope::All => vec![
            resolve_harness_global(opts.from, overrides)?,
            resolve_harness_project(opts.from, opts.project_dir.as_deref(), "project", overrides)?,
        ],
    };

    let src_adapter = adapter_for(opts.from);
    let mut inv = DiscoveredSourceInventory {
        source_root: src_scopes
            .first()
            .map(|p| p.root_dir.clone())
            .unwrap_or_default(),
        ..Default::default()
    };

    let mut skills_map: BTreeMap<String, String> = BTreeMap::new();
    let mut agents_map: BTreeMap<String, String> = BTreeMap::new();
    let mut mcp_map: BTreeMap<String, String> = BTreeMap::new();
    let mut plugins_map: BTreeMap<String, String> = BTreeMap::new();

    for src_paths in &src_scopes {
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

        let loaded_skills = src_adapter.read_skills(src_paths, &read_opts)?;
        inv.warnings.extend(loaded_skills.warnings);
        for (name, skill) in loaded_skills.skills {
            let prefix = if skill.from_legacy_command {
                "[cmd] "
            } else {
                ""
            };
            skills_map.insert(
                name,
                format!("{prefix}{}", truncate_inline(&skill.description, 64)),
            );
        }

        let loaded_agents = src_adapter.read_agents(src_paths)?;
        inv.warnings.extend(loaded_agents.warnings);
        for (name, agent) in loaded_agents.agents {
            let model_tag = agent
                .raw_model
                .as_deref()
                .map(|m| format!("[{m}] "))
                .unwrap_or_default();
            agents_map.insert(
                name,
                format!("{model_tag}{}", truncate_inline(&agent.description, 56)),
            );
        }

        let loaded_mcp = src_adapter.read_mcp(src_paths, &read_opts)?;
        inv.warnings.extend(loaded_mcp.warnings);
        if src_paths.harness == Harness::Claude
            && src_paths.is_global
            && loaded_mcp.servers.is_empty()
            && !include_local
            && loaded_mcp.home_local_count > 0
        {
            inv.home_local_mcp_hint = Some(format!(
                "Found {} Claude local MCP server(s) under projects[HOME] — press L to toggle --include-local-mcp",
                loaded_mcp.home_local_count
            ));
        }
        for (name, srv) in loaded_mcp.servers {
            let transport = match &srv.transport {
                CanonicalMcpTransport::Stdio { command, .. } => format!("stdio: {command}"),
                CanonicalMcpTransport::StreamableHttp { url, .. } => {
                    format!("http: {}", truncate_inline(url, 48))
                }
                CanonicalMcpTransport::Sse { url, .. } => {
                    format!("sse: {}", truncate_inline(url, 48))
                }
                CanonicalMcpTransport::Ws { url, .. } => {
                    format!("ws: {}", truncate_inline(url, 48))
                }
            };
            let disabled_tag = if srv.disabled { " [disabled]" } else { "" };
            mcp_map.insert(name, format!("{transport}{disabled_tag}"));
        }

        let loaded_plugins = src_adapter.read_plugins(src_paths, &read_opts)?;
        inv.warnings.extend(loaded_plugins.warnings);
        for (name, plug) in loaded_plugins.plugins {
            let disabled_tag = if !plug.enabled { " [disabled]" } else { "" };
            plugins_map.insert(
                name,
                format!(
                    "v{} — {} skill(s), {} agent(s), {} MCP{disabled_tag}",
                    plug.version,
                    plug.skills.len(),
                    plug.agents.len(),
                    plug.mcp_servers.len()
                ),
            );
        }
    }

    inv.skills = skills_map
        .into_iter()
        .map(|(name, detail)| DiscoveredSourceItem { name, detail })
        .collect();
    inv.agents = agents_map
        .into_iter()
        .map(|(name, detail)| DiscoveredSourceItem { name, detail })
        .collect();
    inv.mcp = mcp_map
        .into_iter()
        .map(|(name, detail)| DiscoveredSourceItem { name, detail })
        .collect();
    inv.plugins = plugins_map
        .into_iter()
        .map(|(name, detail)| DiscoveredSourceItem { name, detail })
        .collect();

    Ok(inv)
}

/// Validate versions and inspect per-harness `--clean` plans for all targets (used by the TUI
/// to show per-harness `[y/N]` confirmation modals before invoking `run_sync_with_confirm`).
pub fn preview_clean_plans(
    opts: &SyncOptions,
    overrides: &PathOverrides,
) -> Result<Vec<HarnessCleanPlan>, SyncError> {
    if opts.to.is_empty() {
        return Err(SyncError::InvalidArgument(
            "at least one target harness must be specified via --to".to_string(),
        ));
    }
    if opts.to.contains(&opts.from) {
        return Err(SyncError::InvalidArgument(format!(
            "source harness '{}' and target harness '{}' cannot be the same",
            opts.from, opts.from
        )));
    }

    let src_schema = if opts.from == Harness::Opencode {
        OpenCodeSchema::V1
    } else {
        opts.opencode_schema
    };
    let src_ver = probe_harness_version(opts.from, src_schema);
    enforce_version_check(
        &src_ver,
        "source",
        opts.strict_version,
        opts.skip_version_check,
    )?;

    let mut out = Vec::with_capacity(opts.to.len());
    for &target in &opts.to {
        if target == Harness::Opencode {
            let initial_probe = probe_harness_version(target, opts.opencode_schema);
            let (resolved_schema, _) =
                resolve_effective_opencode_schema(opts.opencode_schema, &initial_probe);
            let final_probe = if resolved_schema != opts.opencode_schema {
                probe_harness_version(target, resolved_schema)
            } else {
                initial_probe
            };
            enforce_version_check(
                &final_probe,
                "target",
                opts.strict_version,
                opts.skip_version_check,
            )?;
        } else {
            let tgt_ver = probe_harness_version(target, opts.opencode_schema);
            enforce_version_check(
                &tgt_ver,
                "target",
                opts.strict_version,
                opts.skip_version_check,
            )?;
        }

        let dst_adapter = adapter_for(target);
        let scope_pairs = resolve_scope_pairs(opts.from, target, opts, overrides)?;
        let mut scopes = Vec::with_capacity(scope_pairs.len());
        for (src_paths, dst_paths) in &scope_pairs {
            scopes.push(inspect_scope_clean_plan(
                src_paths,
                dst_paths,
                dst_adapter.as_ref(),
                &opts.categories,
                opts.include_synced_skills,
                opts.also_cli_skills,
                opts.include_builtin_plugins,
            )?);
        }
        out.push(HarnessCleanPlan {
            harness: target,
            scopes,
        });
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::cli::{AgentLayout, CommonArgs, SyncFlags};
    use crate::model::ItemAction;

    #[test]
    fn end_to_end_library_global_sync_idempotency_and_prune() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let claude_home = home.join(".claude");
        let claude_json = home.join(".claude.json");
        let agy_global = home.join(".gemini/config");
        let state_dir = home.join("state");

        // Pre-existing Antigravity-native skill & MCP server
        fs::create_dir_all(agy_global.join("skills/native-agy")).unwrap();
        fs::write(
            agy_global.join("skills/native-agy/SKILL.md"),
            "---\nname: native-agy\ndescription: Native\n---\nKeep me\n",
        )
        .unwrap();
        fs::write(
            agy_global.join("mcp_config.json"),
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "native-server": { "command": "native-bin" }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // Claude skill + agent + MCP
        fs::create_dir_all(claude_home.join("skills/claude-skill")).unwrap();
        fs::write(
            claude_home.join("skills/claude-skill/SKILL.md"),
            "---\nname: claude-skill\ndescription: From Claude\n---\nHello\n",
        )
        .unwrap();
        fs::create_dir_all(claude_home.join("agents")).unwrap();
        fs::write(
            claude_home.join("agents/helper.md"),
            "---\nname: helper\ndescription: Helps\nmodel: sonnet\n---\nAssist.\n",
        )
        .unwrap();
        fs::write(
            &claude_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "claude-http": { "type": "http", "url": "https://example.com/mcp" }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let overrides = PathOverrides {
            home_dir: Some(home.clone()),
            claude_home: Some(claude_home.clone()),
            claude_json: Some(claude_json.clone()),
            agy_global_dir: Some(agy_global.clone()),
            agy_cli_dir: Some(home.join(".gemini/antigravity-cli")),
            state_dir: Some(state_dir.clone()),
            ..Default::default()
        };

        let opts = SyncOptions::from_args(
            &CommonArgs {
                agent_layout: AgentLayout::Flat,
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags::default(),
        );

        let r1 = run_sync_with_overrides(&opts, &overrides).unwrap();
        assert_eq!(
            r1.scopes[0].skills.as_ref().unwrap().items[0].action,
            ItemAction::Created
        );
        assert_eq!(
            r1.scopes[0].agents.as_ref().unwrap().items[0].action,
            ItemAction::Created
        );
        assert_eq!(
            r1.scopes[0].mcp.as_ref().unwrap().items[0].action,
            ItemAction::Created
        );
        assert!(agy_global.join("skills/native-agy/SKILL.md").is_file());

        // Second sync: idempotent
        let r2 = run_sync_with_overrides(&opts, &overrides).unwrap();
        assert_eq!(
            r2.scopes[0].skills.as_ref().unwrap().items[0].action,
            ItemAction::Unchanged
        );
        assert_eq!(
            r2.scopes[0].agents.as_ref().unwrap().items[0].action,
            ItemAction::Unchanged
        );
        assert_eq!(
            r2.scopes[0].mcp.as_ref().unwrap().items[0].action,
            ItemAction::Unchanged
        );

        // Delete Claude skill and re-sync with --prune -> deletes claude-skill, keeps native-agy!
        fs::remove_dir_all(claude_home.join("skills/claude-skill")).unwrap();
        let mut opts_prune = opts.clone();
        opts_prune.prune = true;
        let r3 = run_sync_with_overrides(&opts_prune, &overrides).unwrap();
        assert_eq!(
            r3.scopes[0].skills.as_ref().unwrap().items[0].action,
            ItemAction::Pruned
        );
        assert!(!agy_global.join("skills/claude-skill").exists());
        assert!(agy_global.join("skills/native-agy/SKILL.md").is_file());
    }

    #[test]
    fn parse_confirm_response_defaults_to_no() {
        assert!(parse_confirm_response("y"));
        assert!(parse_confirm_response("Y\n"));
        assert!(parse_confirm_response("  yes  \r\n"));
        assert!(parse_confirm_response("YES"));
        assert!(!parse_confirm_response(""));
        assert!(!parse_confirm_response("\n"));
        assert!(!parse_confirm_response("n"));
        assert!(!parse_confirm_response("N"));
        assert!(!parse_confirm_response("no"));
        assert!(!parse_confirm_response("yess"));
    }

    #[test]
    fn clean_sync_prompts_per_harness_and_respects_decline_vs_confirm() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let claude_home = home.join(".claude");
        let claude_json = home.join(".claude.json");
        let agy_global = home.join(".gemini/config");
        let codex_home = home.join(".codex");
        let codex_skills = home.join(".agents/skills");
        let state_dir = home.join("state");

        // Claude source
        fs::create_dir_all(claude_home.join("skills/src-skill")).unwrap();
        fs::write(
            claude_home.join("skills/src-skill/SKILL.md"),
            "---\nname: src-skill\ndescription: Source skill\n---\nBody\n",
        )
        .unwrap();
        fs::write(
            &claude_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "src-mcp": { "type": "stdio", "command": "npx", "args": ["-y", "src-srv"] }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        // Pre-existing native items in AGY (will be declined -> must stay untouched)
        fs::create_dir_all(agy_global.join("skills/native-agy")).unwrap();
        fs::write(
            agy_global.join("skills/native-agy/SKILL.md"),
            "---\nname: native-agy\ndescription: Native\n---\nKeep\n",
        )
        .unwrap();

        // Pre-existing native items in Codex (will be confirmed -> must be wiped, preserving TOML comments & [projects.*])
        fs::create_dir_all(codex_skills.join("native-codex")).unwrap();
        fs::write(
            codex_skills.join("native-codex/SKILL.md"),
            "---\nname: native-codex\ndescription: Native\n---\nDelete me\n",
        )
        .unwrap();
        fs::create_dir_all(&codex_home).unwrap();
        fs::write(
            codex_home.join("config.toml"),
            "# Top comment\nmodel = \"gpt-6\"\n\n[projects.\"/work\"]\ntrust_level = \"trusted\"\n\n[mcp_servers.old_native]\ncommand = \"old-bin\"\n",
        )
        .unwrap();

        let overrides = PathOverrides {
            home_dir: Some(home.clone()),
            claude_home: Some(claude_home),
            claude_json: Some(claude_json),
            agy_global_dir: Some(agy_global.clone()),
            agy_cli_dir: Some(home.join(".gemini/antigravity-cli")),
            codex_home: Some(codex_home.clone()),
            codex_skills_dir: Some(codex_skills.clone()),
            state_dir: Some(state_dir),
            ..Default::default()
        };

        let opts = SyncOptions::from_args(
            &CommonArgs {
                from: Some(Harness::Claude),
                to: Some(vec![Harness::Agy, Harness::Codex]),
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags {
                clean: true,
                ..Default::default()
            },
        );

        let mut prompted = Vec::new();
        let report = run_sync_with_confirm(&opts, &overrides, |plan| {
            prompted.push(plan.harness);
            Ok(plan.harness == Harness::Codex)
        })
        .unwrap();

        assert_eq!(prompted, vec![Harness::Agy, Harness::Codex]);
        assert_eq!(report.scopes.len(), 2);
        assert!(report.scopes[0].cancelled);
        assert!(!report.scopes[1].cancelled);

        // AGY was declined: native preserved, source NOT synced
        assert!(agy_global.join("skills/native-agy/SKILL.md").is_file());
        assert!(!agy_global.join("skills/src-skill").exists());

        // Codex was confirmed: native wiped, source synced, TOML comments & [projects.*] preserved
        assert!(!codex_skills.join("native-codex").exists());
        assert!(codex_skills.join("src-skill/SKILL.md").is_file());
        let toml = fs::read_to_string(codex_home.join("config.toml")).unwrap();
        assert!(toml.contains("# Top comment"));
        assert!(toml.contains("model = \"gpt-6\""));
        assert!(toml.contains("[projects.\"/work\"]"));
        assert!(!toml.contains("old_native"));
        assert!(toml.contains("src-mcp"));
    }

    #[test]
    fn selected_items_filter_syncs_only_ticked_skills_agents_mcp_and_plugins() {
        use std::collections::BTreeSet;
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        let claude_home = home.join(".claude");
        let claude_json = home.join(".claude.json");
        let agy_global = home.join(".gemini/config");
        let state_dir = home.join("state");

        // 2 skills, 2 agents, 2 MCPs, 2 plugins in Claude source
        for s in ["keep-skill", "skip-skill"] {
            fs::create_dir_all(claude_home.join(format!("skills/{s}"))).unwrap();
            fs::write(
                claude_home.join(format!("skills/{s}/SKILL.md")),
                format!("---\nname: {s}\ndescription: Skill {s}\n---\nBody\n"),
            )
            .unwrap();
        }
        fs::create_dir_all(claude_home.join("agents")).unwrap();
        for a in ["keep-agent", "skip-agent"] {
            fs::write(
                claude_home.join(format!("agents/{a}.md")),
                format!("---\nname: {a}\ndescription: Agent {a}\n---\nPrompt\n"),
            )
            .unwrap();
        }
        fs::write(
            &claude_json,
            serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "keep-mcp": { "type": "stdio", "command": "npx", "args": ["-y", "k"] },
                    "skip-mcp": { "type": "stdio", "command": "npx", "args": ["-y", "s"] }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let p_keep = claude_home.join("plugins/cache/mp/keep-plug/1.0.0");
        let p_skip = claude_home.join("plugins/cache/mp/skip-plug/1.0.0");
        for (name, dir) in [("keep-plug", &p_keep), ("skip-plug", &p_skip)] {
            fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
            fs::write(
                dir.join(".claude-plugin/plugin.json"),
                format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
            )
            .unwrap();
        }
        fs::write(
            claude_home.join("plugins/installed_plugins.json"),
            serde_json::to_string_pretty(&json!({
                "version": 2,
                "plugins": {
                    "keep-plug@mp": [{ "scope": "user", "installPath": p_keep.to_string_lossy(), "version": "1.0.0" }],
                    "skip-plug@mp": [{ "scope": "user", "installPath": p_skip.to_string_lossy(), "version": "1.0.0" }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let overrides = PathOverrides {
            home_dir: Some(home.clone()),
            claude_home: Some(claude_home),
            claude_json: Some(claude_json),
            agy_global_dir: Some(agy_global.clone()),
            agy_cli_dir: Some(home.join(".gemini/antigravity-cli")),
            state_dir: Some(state_dir),
            ..Default::default()
        };

        let mut opts = SyncOptions::from_args(
            &CommonArgs {
                skip_version_check: true,
                ..Default::default()
            },
            &SyncFlags::default(),
        );

        // Verify discover_source_inventory sees all 2 of each
        let inv = discover_source_inventory(&opts, &overrides).unwrap();
        assert_eq!(inv.skills.len(), 2);
        assert_eq!(inv.agents.len(), 2);
        assert_eq!(inv.mcp.len(), 2);
        assert_eq!(inv.plugins.len(), 2);

        // Tick only the `keep-*` items
        opts.selected_items.skills = Some(BTreeSet::from(["keep-skill".to_string()]));
        opts.selected_items.agents = Some(BTreeSet::from(["keep-agent".to_string()]));
        opts.selected_items.mcp = Some(BTreeSet::from(["keep-mcp".to_string()]));
        opts.selected_items.plugins = Some(BTreeSet::from(["keep-plug".to_string()]));

        run_sync_with_overrides(&opts, &overrides).unwrap();

        assert!(agy_global.join("skills/keep-skill/SKILL.md").is_file());
        assert!(!agy_global.join("skills/skip-skill").exists());
        assert!(agy_global.join("agents/keep-agent.md").is_file());
        assert!(!agy_global.join("agents/skip-agent.md").exists());
        assert!(agy_global.join("plugins/keep-plug/plugin.json").is_file());
        assert!(!agy_global.join("plugins/skip-plug").exists());
        let mcp_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(agy_global.join("mcp_config.json")).unwrap())
                .unwrap();
        assert!(mcp_json["mcpServers"]["keep-mcp"].is_object());
        assert!(mcp_json["mcpServers"].get("skip-mcp").is_none());
    }
}
