use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::adapters::plugins::{
    check_plugin_compatibility, check_plugin_compatibility_for_targets,
    summarize_incompatible_plugin_reason, PluginCompatibility, ReadPluginsResult,
};
use crate::adapters::{
    adapter_for, apply_skills_sync, effective_mcp_path, execute_scope_clean,
    inspect_scope_clean_plan, AdapterReadOptions, AdapterWriteOptions, ConfirmedOverwrites,
    HarnessAdapter, HarnessCleanPlan, ReadAgentsResult, ReadInstructionsResult, ReadMcpResult,
    ReadSkillsResult, ScopeCleanPlan, ScopeCleanReport,
};
use crate::cli::{AgentLayout, Category, Scope, SyncOptions};
use crate::error::SyncError;
use crate::frontmatter::{get_str, parse_markdown};
use crate::fs_utils::{
    ensure_git_info_exclude, hash_bytes, hash_directory_with_override, is_same_path,
    should_skip_bundle_entry, GitExcludeOutcome,
};
use crate::model::{
    CanonicalMcpServer, CanonicalMcpTransport, CategoryReport, Harness, OpenCodeSchema,
};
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<CategoryReport>,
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
                    + s.instructions.as_ref().map_or(0, |c| c.warnings.len())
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
    loaded_instructions: Option<ReadInstructionsResult>,
}

/// Classification of an already-existing item in a target harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DuplicateKind {
    /// Target already has an identical copy.
    Identical,
    /// Target has a `harness-sync`-managed item that differs from the incoming source item.
    ManagedModified,
    /// Target has an unmanaged native item with the same name and differing content.
    UnmanagedConflict,
}

/// Detailed description of one colliding/existing item in a target harness for review & confirm.
#[derive(Debug, Clone)]
pub struct DuplicateItem {
    pub target: Harness,
    pub scope: String,
    pub category: Category,
    pub name: String,
    pub display_name: String,
    pub kind: DuplicateKind,
    pub target_path: PathBuf,
    pub source_summary: String,
    pub target_summary: String,
}

/// Consolidated duplicate/conflict plan for one target harness across selected scopes.
#[derive(Debug, Clone)]
pub struct HarnessDuplicatePlan {
    pub harness: Harness,
    pub items: Vec<DuplicateItem>,
}

/// Confirmed per-`(target_harness, scope)` overwrite allowlists.
pub type ScopeOverwriteMap = BTreeMap<(Harness, String), ConfirmedOverwrites>;

/// Record a user-confirmed duplicate item into a `ScopeOverwriteMap`.
pub fn record_confirmed_overwrite(map: &mut ScopeOverwriteMap, item: &DuplicateItem) {
    let entry = map.entry((item.target, item.scope.clone())).or_default();
    match item.category {
        Category::Skills => {
            entry.skills.insert(item.name.clone());
        }
        Category::Agents => {
            entry.agents.insert(item.name.clone());
        }
        Category::Mcp => {
            entry.mcp.insert(item.name.clone());
        }
        Category::Plugins => {
            entry.plugins.insert(item.name.clone());
        }
        Category::Instructions => {
            entry.instructions.insert(item.name.clone());
            if let Some(fname) = item.target_path.file_name().and_then(|n| n.to_str()) {
                entry.instructions.insert(fname.to_string());
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DuplicatePromptAction {
    OverwriteAll,
    SkipAll,
    InspectPerItem,
}

fn parse_duplicate_prompt_action(input: &str) -> DuplicatePromptAction {
    match input.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" | "a" | "all" => DuplicatePromptAction::OverwriteAll,
        "i" | "inspect" => DuplicatePromptAction::InspectPerItem,
        _ => DuplicatePromptAction::SkipAll,
    }
}

/// Interactive CLI prompt to review & confirm overwriting existing target items (`[y=all / n=skip all / i=inspect]`).
/// Defaults to skipping on EOF / empty input so non-interactive scripts stay safe.
pub fn interactive_confirm_duplicates(
    plan: &HarnessDuplicatePlan,
) -> Result<ScopeOverwriteMap, SyncError> {
    let mut confirmed = ScopeOverwriteMap::new();
    if plan.items.is_empty() {
        return Ok(confirmed);
    }

    let notice = crate::output::format_duplicate_confirm_notice(plan);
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
            "\n  -> Preserving existing item(s) in {} (no input / EOF; pass --force to overwrite non-interactively).",
            plan.harness
        );
        return Ok(confirmed);
    }

    match parse_duplicate_prompt_action(&input) {
        DuplicatePromptAction::OverwriteAll => {
            for item in &plan.items {
                record_confirmed_overwrite(&mut confirmed, item);
            }
        }
        DuplicatePromptAction::SkipAll => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(
                stderr,
                "  -> Preserving existing duplicate item(s) in {}.",
                plan.harness
            );
        }
        DuplicatePromptAction::InspectPerItem => {
            let total = plan.items.len();
            for (idx, item) in plan.items.iter().enumerate() {
                let prompt = crate::output::format_duplicate_item_prompt(idx, total, item);
                {
                    let mut stderr = io::stderr().lock();
                    write!(stderr, "{prompt}")
                        .and_then(|_| stderr.flush())
                        .map_err(|e| SyncError::io("<stderr>", e))?;
                }
                let mut ans = String::new();
                let n = io::stdin()
                    .read_line(&mut ans)
                    .map_err(|e| SyncError::io("<stdin>", e))?;
                if n == 0 {
                    break;
                }
                if parse_confirm_response(&ans) {
                    record_confirmed_overwrite(&mut confirmed, item);
                }
            }
        }
    }

    Ok(confirmed)
}

/// Execute the sync operation across all selected target harnesses, scopes, and categories.
pub fn run_sync(opts: &SyncOptions) -> Result<SyncReport, SyncError> {
    let overrides = overrides_from_options(opts);
    run_sync_with_callbacks(
        opts,
        &overrides,
        false,
        interactive_confirm_clean,
        interactive_confirm_duplicates,
    )
}

pub fn run_sync_with_overrides(
    opts: &SyncOptions,
    overrides: &PathOverrides,
) -> Result<SyncReport, SyncError> {
    run_sync_with_callbacks(
        opts,
        overrides,
        false,
        |_plan| Ok(false),
        |_dup_plan| Ok(ScopeOverwriteMap::new()),
    )
}

pub fn run_sync_with_confirm<F>(
    opts: &SyncOptions,
    overrides: &PathOverrides,
    confirm_fn: F,
) -> Result<SyncReport, SyncError>
where
    F: FnMut(&HarnessCleanPlan) -> Result<bool, SyncError>,
{
    run_sync_with_callbacks(opts, overrides, false, confirm_fn, |_dup_plan| {
        Ok(ScopeOverwriteMap::new())
    })
}

pub fn run_sync_with_callbacks<FC, FD>(
    opts: &SyncOptions,
    overrides: &PathOverrides,
    require_explicit_overwrite_confirm: bool,
    mut confirm_clean_fn: FC,
    mut confirm_duplicates_fn: FD,
) -> Result<SyncReport, SyncError>
where
    FC: FnMut(&HarnessCleanPlan) -> Result<bool, SyncError>,
    FD: FnMut(&HarnessDuplicatePlan) -> Result<ScopeOverwriteMap, SyncError>,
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

            let mut loaded_instructions = if opts.has_category(Category::Instructions) {
                Some(src_adapter.read_instructions(&src_paths)?)
            } else {
                None
            };
            if let (Some(ref mut loaded), Some(ref allowed)) =
                (&mut loaded_instructions, &opts.selected_items.instructions)
            {
                loaded.instructions.retain(|k, _| allowed.contains(k));
            }

            prepared_scopes.push(PreparedScope {
                src_paths,
                dst_paths,
                include_local,
                loaded_skills,
                loaded_agents,
                loaded_mcp,
                loaded_plugins,
                loaded_instructions,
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
                confirm_clean_fn(&harness_plan)?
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
                        instructions: None,
                        warnings,
                    });
                }
                continue;
            }
            Some(plans)
        } else {
            None
        };

        let mut base_write_opts = AdapterWriteOptions {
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
            confirmed_overwrites: ConfirmedOverwrites::default(),
            require_explicit_overwrite_confirm,
        };

        // 5. Optional duplicate/conflict inspection + user review & confirmation
        let confirmed_overwrites_map = if !opts.dry_run && !opts.clean && !opts.force {
            let mut dup_items = Vec::new();
            for ps in &prepared_scopes {
                let manifest = SyncManifest::load(&state_dir, target, &ps.dst_paths.root_dir)?;
                let found = inspect_scope_duplicates(
                    ps,
                    dst_adapter.as_ref(),
                    &manifest,
                    &base_write_opts,
                    false,
                )?;
                for item in found {
                    let needs_confirm = match item.kind {
                        DuplicateKind::UnmanagedConflict => true,
                        DuplicateKind::ManagedModified => require_explicit_overwrite_confirm,
                        DuplicateKind::Identical => false,
                    };
                    if needs_confirm {
                        dup_items.push(item);
                    }
                }
            }
            if !dup_items.is_empty() {
                confirm_duplicates_fn(&HarnessDuplicatePlan {
                    harness: target,
                    items: dup_items,
                })?
            } else {
                ScopeOverwriteMap::new()
            }
        } else {
            ScopeOverwriteMap::new()
        };

        for (idx, ps) in prepared_scopes.into_iter().enumerate() {
            let mut manifest = SyncManifest::load(&state_dir, target, &ps.dst_paths.root_dir)?;
            let mut scope_warnings = target_version_warnings.clone();
            let mut write_opts = base_write_opts.clone();
            if let Some(confirmed) =
                confirmed_overwrites_map.get(&(target, ps.dst_paths.scope_label.clone()))
            {
                write_opts.confirmed_overwrites = confirmed.clone();
            }
            // Also keep base_write_opts unused-mut lint happy if needed
            let _ = &mut base_write_opts;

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

            let instructions_report = if let Some(loaded) = ps.loaded_instructions {
                let mut rep = dst_adapter.write_instructions(
                    &loaded.instructions,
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
                instructions: instructions_report,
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

fn count_dir_files(dir: &Path) -> usize {
    WalkDir::new(dir)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_type().is_file() && !e.file_name().to_str().is_some_and(should_skip_bundle_entry)
        })
        .count()
}

fn summarize_mcp_transport(srv: &CanonicalMcpServer) -> String {
    let base = match &srv.transport {
        CanonicalMcpTransport::Stdio { command, args, .. } => {
            if args.is_empty() {
                format!("stdio: {command}")
            } else {
                format!("stdio: {command} {}", truncate_inline(&args.join(" "), 36))
            }
        }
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
    if srv.disabled {
        format!("{base} [disabled]")
    } else {
        base
    }
}

fn summarize_text_preview(content: &str) -> String {
    let bytes = content.len();
    let lines = content.lines().count();
    let first_non_empty = content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("(empty)");
    format!(
        "{bytes}B, {lines} line(s) — {}",
        truncate_inline(first_non_empty, 48)
    )
}

fn summarize_existing_skill(dir: &Path) -> String {
    let files = count_dir_files(dir);
    let skill_md = dir.join("SKILL.md");
    if let Ok(raw) = fs::read_to_string(&skill_md) {
        if let Ok(parsed) = parse_markdown(&raw) {
            if let Some(desc) = parsed
                .frontmatter
                .as_ref()
                .and_then(|fm| get_str(fm, "description"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return format!("{} ({files} file(s))", truncate_inline(desc, 48));
            }
        }
        return format!("SKILL.md ({files} file(s), {}B)", raw.len());
    }
    format!("existing directory ({files} entry(ies))")
}

fn summarize_existing_agent(path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(path) else {
        return path.display().to_string();
    };
    if path.extension().is_some_and(|e| e == "toml") {
        if let Ok(doc) = raw.parse::<toml_edit::DocumentMut>() {
            let desc = doc
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("Codex agent");
            let model = doc
                .get("model")
                .and_then(|v| v.as_str())
                .map(|m| format!("[{m}] "))
                .unwrap_or_default();
            return format!("{model}{}", truncate_inline(desc, 48));
        }
    } else if let Ok(parsed) = parse_markdown(&raw) {
        if let Some(fm) = parsed.frontmatter {
            let desc = get_str(&fm, "description").unwrap_or("agent");
            let model = get_str(&fm, "model")
                .map(|m| format!("[{m}] "))
                .unwrap_or_default();
            return format!("{model}{}", truncate_inline(desc, 48));
        }
    }
    summarize_text_preview(&raw)
}

fn load_prepared_scope(
    opts: &SyncOptions,
    src_adapter: &dyn HarnessAdapter,
    src_paths: HarnessPaths,
    dst_paths: HarnessPaths,
) -> Result<PreparedScope, SyncError> {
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
    if let (Some(ref mut loaded), Some(ref allowed)) = (&mut loaded_mcp, &opts.selected_items.mcp) {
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

    let mut loaded_instructions = if opts.has_category(Category::Instructions) {
        Some(src_adapter.read_instructions(&src_paths)?)
    } else {
        None
    };
    if let (Some(ref mut loaded), Some(ref allowed)) =
        (&mut loaded_instructions, &opts.selected_items.instructions)
    {
        loaded.instructions.retain(|k, _| allowed.contains(k));
    }

    Ok(PreparedScope {
        src_paths,
        dst_paths,
        include_local,
        loaded_skills,
        loaded_agents,
        loaded_mcp,
        loaded_plugins,
        loaded_instructions,
    })
}

fn inspect_scope_duplicates(
    ps: &PreparedScope,
    dst_adapter: &dyn HarnessAdapter,
    manifest: &SyncManifest,
    write_opts: &AdapterWriteOptions,
    include_identical: bool,
) -> Result<Vec<DuplicateItem>, SyncError> {
    let mut items = Vec::new();
    let target = ps.dst_paths.harness;
    let scope = ps.dst_paths.scope_label.clone();

    // 1. Skills
    if let Some(ref loaded) = ps.loaded_skills {
        if !is_same_path(&ps.src_paths.skills_dir, &ps.dst_paths.skills_dir) {
            for (name, skill) in &loaded.skills {
                let target_dir = ps.dst_paths.skills_dir.join(name);
                if !target_dir.exists() {
                    continue;
                }
                let (rendered_bytes, _) = dst_adapter.render_skill_md(skill, write_opts)?;
                let desired_hash = match &skill.bundle_dir {
                    Some(dir_path) => {
                        hash_directory_with_override(dir_path, Some(("SKILL.md", &rendered_bytes)))?
                    }
                    None => hash_bytes(&rendered_bytes),
                };
                let existing_hash = hash_directory_with_override(&target_dir, None)?;
                let already_matches = existing_hash == desired_hash
                    || (skill.bundle_dir.is_none()
                        && target_dir.join("SKILL.md").is_file()
                        && fs::read(target_dir.join("SKILL.md"))
                            .map(|b| hash_bytes(&b) == desired_hash)
                            .unwrap_or(false));
                let is_managed = manifest.skills.contains_key(name);
                let kind = if already_matches {
                    DuplicateKind::Identical
                } else if is_managed {
                    DuplicateKind::ManagedModified
                } else {
                    DuplicateKind::UnmanagedConflict
                };
                if !include_identical && kind == DuplicateKind::Identical {
                    continue;
                }
                let src_files = skill.bundle_dir.as_deref().map_or(1, count_dir_files);
                items.push(DuplicateItem {
                    target,
                    scope: scope.clone(),
                    category: Category::Skills,
                    name: name.clone(),
                    display_name: name.clone(),
                    kind,
                    target_path: target_dir.clone(),
                    source_summary: format!(
                        "{} ({src_files} file(s))",
                        truncate_inline(&skill.description, 48)
                    ),
                    target_summary: summarize_existing_skill(&target_dir),
                });
            }
        }
    }

    // 2. Agents
    if let Some(ref loaded) = ps.loaded_agents {
        let target_agent_names = dst_adapter.list_target_agent_names(&ps.dst_paths);
        for (name, agent) in &loaded.agents {
            let (target_path, desired_bytes) =
                dst_adapter.preview_agent_target(agent, &ps.dst_paths, write_opts)?;
            let desired_hash = hash_bytes(&desired_bytes);
            let prev_managed = manifest.agents.get(name);
            let is_managed = prev_managed.is_some();

            let alt_path = if target == Harness::Agy {
                match write_opts.agent_layout {
                    AgentLayout::Flat => Some(ps.dst_paths.agents_dir.join(name).join("agent.md")),
                    AgentLayout::Dir => Some(ps.dst_paths.agents_dir.join(format!("{name}.md"))),
                }
            } else {
                None
            };
            let layout_changed = prev_managed
                .as_ref()
                .is_some_and(|m| m.layout != write_opts.agent_layout && target == Harness::Agy);

            let (eff_path, already_matches) = if target_path.is_file() {
                let ex_hash = hash_bytes(
                    &fs::read(&target_path).map_err(|e| SyncError::io(&target_path, e))?,
                );
                (
                    target_path.clone(),
                    ex_hash == desired_hash && !layout_changed,
                )
            } else if let Some(ref ap) = alt_path.filter(|p| p.is_file()) {
                (ap.clone(), false)
            } else if target_agent_names.contains(name) {
                (target_path.clone(), false)
            } else {
                continue;
            };

            let kind = if already_matches {
                DuplicateKind::Identical
            } else if is_managed {
                DuplicateKind::ManagedModified
            } else {
                DuplicateKind::UnmanagedConflict
            };
            if !include_identical && kind == DuplicateKind::Identical {
                continue;
            }
            let model_tag = agent
                .raw_model
                .as_deref()
                .map(|m| format!("[{m}] "))
                .unwrap_or_default();
            items.push(DuplicateItem {
                target,
                scope: scope.clone(),
                category: Category::Agents,
                name: name.clone(),
                display_name: name.clone(),
                kind,
                target_path: eff_path.clone(),
                source_summary: format!("{model_tag}{}", truncate_inline(&agent.description, 48)),
                target_summary: summarize_existing_agent(&eff_path),
            });
        }
    }

    // 3. MCP Servers
    if let Some(ref loaded) = ps.loaded_mcp {
        let target_hashes = dst_adapter.read_target_mcp_hashes(&ps.dst_paths)?;
        let target_existing_mcp = dst_adapter
            .read_mcp(&ps.dst_paths, &AdapterReadOptions::default())
            .map(|r| r.servers)
            .unwrap_or_default();
        let mcp_path = effective_mcp_path(&ps.dst_paths).to_path_buf();

        for (name, srv) in &loaded.servers {
            let Some(desired_hash) = dst_adapter.preview_mcp_hash(srv, write_opts)? else {
                continue;
            };
            let Some(existing_hash) = target_hashes.get(name) else {
                continue;
            };
            let already_matches = *existing_hash == desired_hash;
            let is_managed = manifest.mcp_servers.contains_key(name);
            let kind = if already_matches {
                DuplicateKind::Identical
            } else if is_managed {
                DuplicateKind::ManagedModified
            } else {
                DuplicateKind::UnmanagedConflict
            };
            if !include_identical && kind == DuplicateKind::Identical {
                continue;
            }
            let target_summary = target_existing_mcp
                .get(name)
                .map(summarize_mcp_transport)
                .unwrap_or_else(|| "existing MCP server entry".to_string());
            items.push(DuplicateItem {
                target,
                scope: scope.clone(),
                category: Category::Mcp,
                name: name.clone(),
                display_name: name.clone(),
                kind,
                target_path: mcp_path.clone(),
                source_summary: summarize_mcp_transport(srv),
                target_summary,
            });
        }
    }

    // 4. Plugins
    if let Some(ref loaded) = ps.loaded_plugins {
        if !is_same_path(&ps.src_paths.plugins_dir, &ps.dst_paths.plugins_dir) {
            for (name, plugin) in &loaded.plugins {
                if let PluginCompatibility::Incompatible { .. } =
                    check_plugin_compatibility(plugin, target)
                {
                    continue;
                }
                let Some((target_path, already_matches, target_summary)) =
                    dst_adapter.inspect_target_plugin(plugin, &ps.dst_paths, write_opts)?
                else {
                    continue;
                };
                let is_managed = manifest.plugins.contains_key(name);
                let kind = if already_matches {
                    DuplicateKind::Identical
                } else if is_managed {
                    DuplicateKind::ManagedModified
                } else {
                    DuplicateKind::UnmanagedConflict
                };
                if !include_identical && kind == DuplicateKind::Identical {
                    continue;
                }
                items.push(DuplicateItem {
                    target,
                    scope: scope.clone(),
                    category: Category::Plugins,
                    name: name.clone(),
                    display_name: name.clone(),
                    kind,
                    target_path,
                    source_summary: format!(
                        "v{}, {} skill(s), {} agent(s), {} MCP",
                        plugin.version,
                        plugin.skills.len(),
                        plugin.agents.len(),
                        plugin.mcp_servers.len()
                    ),
                    target_summary,
                });
            }
        }
    }

    // 5. Instructions (`CLAUDE.md` <-> `AGENTS.md`)
    if let Some(ref loaded) = ps.loaded_instructions {
        let dst_file = &ps.dst_paths.instructions_file;
        let dst_name = dst_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("AGENTS.md")
            .to_string();
        for (src_name, instr) in &loaded.instructions {
            if is_same_path(&instr.source_path, dst_file) || !dst_file.is_file() {
                continue;
            }
            let desired_hash = hash_bytes(instr.content.as_bytes());
            let existing_raw =
                fs::read_to_string(dst_file).map_err(|e| SyncError::io(dst_file, e))?;
            let existing_hash = hash_bytes(existing_raw.as_bytes());
            let already_matches = existing_hash == desired_hash;
            let is_managed = manifest.instructions.contains_key(&dst_name);
            let kind = if already_matches {
                DuplicateKind::Identical
            } else if is_managed {
                DuplicateKind::ManagedModified
            } else {
                DuplicateKind::UnmanagedConflict
            };
            if !include_identical && kind == DuplicateKind::Identical {
                continue;
            }
            let display_name = if src_name == &dst_name {
                dst_name.clone()
            } else {
                format!("{src_name} -> {dst_name}")
            };
            items.push(DuplicateItem {
                target,
                scope: scope.clone(),
                category: Category::Instructions,
                name: src_name.clone(),
                display_name,
                kind,
                target_path: dst_file.clone(),
                source_summary: summarize_text_preview(&instr.content),
                target_summary: summarize_text_preview(&existing_raw),
            });
        }
    }

    Ok(items)
}

/// Preview duplicate/existing target items across all targets and scopes (used by the TUI
/// `DuplicateConfirm` modal before overwriting any existing target config).
pub fn preview_duplicate_items(
    opts: &SyncOptions,
    overrides: &PathOverrides,
    include_managed_modified: bool,
) -> Result<Vec<DuplicateItem>, SyncError> {
    if opts.to.is_empty() || opts.to.contains(&opts.from) {
        return Ok(Vec::new());
    }
    let state_dir = overrides.resolve_state_dir()?;
    let src_adapter = adapter_for(opts.from);
    let mut out = Vec::new();

    for &target in &opts.to {
        let effective_oc_schema = if target == Harness::Opencode {
            let probe = probe_harness_version(target, opts.opencode_schema);
            resolve_effective_opencode_schema(opts.opencode_schema, &probe).0
        } else {
            opts.opencode_schema
        };
        let dst_adapter = adapter_for(target);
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
            require_explicit_overwrite_confirm: include_managed_modified,
        };
        let scope_pairs = resolve_scope_pairs(opts.from, target, opts, overrides)?;
        for (src_paths, dst_paths) in scope_pairs {
            let ps = load_prepared_scope(opts, src_adapter.as_ref(), src_paths, dst_paths)?;
            let manifest = SyncManifest::load(&state_dir, target, &ps.dst_paths.root_dir)?;
            let found =
                inspect_scope_duplicates(&ps, dst_adapter.as_ref(), &manifest, &write_opts, false)?;
            for item in found {
                let keep = match item.kind {
                    DuplicateKind::UnmanagedConflict => true,
                    DuplicateKind::ManagedModified => include_managed_modified,
                    DuplicateKind::Identical => false,
                };
                if keep {
                    out.push(item);
                }
            }
        }
    }

    Ok(out)
}

/// Summary of one discovered item from a source harness (for interactive TUI ticking).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredSourceItem {
    pub name: String,
    pub detail: String,
    pub selectable: bool,
    pub unsupported_reason: Option<String>,
    pub duplicate_badge: Option<String>,
    pub has_conflict: bool,
}

/// All items discovered in a source harness across the active scope(s) for interactive TUI selection.
#[derive(Debug, Clone, Default)]
pub struct DiscoveredSourceInventory {
    pub source_root: PathBuf,
    pub skills: Vec<DiscoveredSourceItem>,
    pub agents: Vec<DiscoveredSourceItem>,
    pub mcp: Vec<DiscoveredSourceItem>,
    pub plugins: Vec<DiscoveredSourceItem>,
    pub instructions: Vec<DiscoveredSourceItem>,
    pub warnings: Vec<String>,
    pub home_local_mcp_hint: Option<String>,
    pub incompatible_plugins_count: usize,
    pub duplicate_conflict_count: usize,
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

/// Discover all skills, agents, MCP servers, installed plugins, and instruction files in the source
/// harness for the configured scope, target compatibility, and duplicate indicators.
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
    let mut plugins_map: BTreeMap<String, (String, bool, Option<String>)> = BTreeMap::new();
    let mut instructions_map: BTreeMap<String, String> = BTreeMap::new();

    for src_paths in &src_scopes {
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
            mcp_map.insert(name, summarize_mcp_transport(&srv));
        }

        let loaded_plugins = src_adapter.read_plugins(src_paths, &read_opts)?;
        inv.warnings.extend(loaded_plugins.warnings);
        for (name, plug) in loaded_plugins.plugins {
            let disabled_tag = if !plug.enabled { " [disabled]" } else { "" };
            let active_targets: Vec<Harness> = opts
                .to
                .iter()
                .copied()
                .filter(|&t| t != opts.from)
                .collect();
            let (supported, unsupported) = if active_targets.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                check_plugin_compatibility_for_targets(&plug, &active_targets)
            };

            let (selectable, unsupported_reason, compat_note) =
                if !active_targets.is_empty() && supported.is_empty() {
                    (
                        false,
                        Some(summarize_incompatible_plugin_reason(&plug, &unsupported)),
                        String::new(),
                    )
                } else if !unsupported.is_empty() {
                    let sup_csv = supported
                        .iter()
                        .map(|h| h.id())
                        .collect::<Vec<_>>()
                        .join(",");
                    let unsup_csv = unsupported
                        .iter()
                        .map(|(h, _)| h.id())
                        .collect::<Vec<_>>()
                        .join(",");
                    (
                        true,
                        None,
                        format!(" (only: {sup_csv}; ignored on: {unsup_csv})"),
                    )
                } else {
                    (true, None, String::new())
                };

            let detail = format!(
                "v{} — {} skill(s), {} agent(s), {} MCP{disabled_tag}{compat_note}",
                plug.version,
                plug.skills.len(),
                plug.agents.len(),
                plug.mcp_servers.len()
            );
            plugins_map.insert(name, (detail, selectable, unsupported_reason));
        }

        let loaded_instructions = src_adapter.read_instructions(src_paths)?;
        inv.warnings.extend(loaded_instructions.warnings);
        for (name, instr) in loaded_instructions.instructions {
            let scope_tag = if src_scopes.len() > 1 {
                format!("[{}] ", src_paths.scope_label)
            } else {
                String::new()
            };
            instructions_map.insert(
                name,
                format!("{scope_tag}{}", summarize_text_preview(&instr.content)),
            );
        }
    }

    // Annotate duplicate / existing target indicators across selected targets
    let mut dup_states: BTreeMap<(Category, String), (DuplicateKind, BTreeSet<String>)> =
        BTreeMap::new();
    if let Ok(state_dir) = overrides.resolve_state_dir() {
        for &target in &opts.to {
            if target == opts.from {
                continue;
            }
            let effective_oc_schema = if target == Harness::Opencode {
                let probe = probe_harness_version(target, opts.opencode_schema);
                resolve_effective_opencode_schema(opts.opencode_schema, &probe).0
            } else {
                opts.opencode_schema
            };
            let dst_adapter = adapter_for(target);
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
                require_explicit_overwrite_confirm: true,
            };
            let Ok(pairs) = resolve_scope_pairs(opts.from, target, opts, overrides) else {
                continue;
            };
            for (src_paths, dst_paths) in pairs {
                let mut check_opts = opts.clone();
                check_opts.selected_items = crate::cli::SelectedItems::default();
                check_opts.categories = vec![
                    Category::Skills,
                    Category::Agents,
                    Category::Mcp,
                    Category::Plugins,
                    Category::Instructions,
                ];
                let Ok(ps) =
                    load_prepared_scope(&check_opts, src_adapter.as_ref(), src_paths, dst_paths)
                else {
                    continue;
                };
                let Ok(manifest) = SyncManifest::load(&state_dir, target, &ps.dst_paths.root_dir)
                else {
                    continue;
                };
                if let Ok(found) = inspect_scope_duplicates(
                    &ps,
                    dst_adapter.as_ref(),
                    &manifest,
                    &write_opts,
                    true,
                ) {
                    for d in found {
                        let entry = dup_states
                            .entry((d.category, d.name.clone()))
                            .or_insert_with(|| (d.kind, BTreeSet::new()));
                        if d.kind > entry.0 {
                            entry.0 = d.kind;
                        }
                        entry.1.insert(d.target.id().to_string());
                    }
                }
            }
        }
    }

    let make_item = |cat: Category,
                     name: String,
                     detail: String,
                     selectable: bool,
                     unsupported_reason: Option<String>|
     -> DiscoveredSourceItem {
        let (duplicate_badge, has_conflict) = if selectable {
            if let Some((kind, targets)) = dup_states.get(&(cat, name.clone())) {
                let tlist: Vec<String> = targets.iter().cloned().collect();
                let tstr = tlist.join(",");
                match kind {
                    DuplicateKind::UnmanagedConflict => (Some(format!("[DUP: {tstr}]")), true),
                    DuplicateKind::ManagedModified => (Some(format!("[UPDATE: {tstr}]")), true),
                    DuplicateKind::Identical => (Some(format!("[EXISTS: {tstr}]")), false),
                }
            } else {
                (None, false)
            }
        } else {
            (None, false)
        };
        DiscoveredSourceItem {
            name,
            detail,
            selectable,
            unsupported_reason,
            duplicate_badge,
            has_conflict,
        }
    };

    inv.skills = skills_map
        .into_iter()
        .map(|(n, d)| make_item(Category::Skills, n, d, true, None))
        .collect();
    inv.agents = agents_map
        .into_iter()
        .map(|(n, d)| make_item(Category::Agents, n, d, true, None))
        .collect();
    inv.mcp = mcp_map
        .into_iter()
        .map(|(n, d)| make_item(Category::Mcp, n, d, true, None))
        .collect();
    inv.plugins = plugins_map
        .into_iter()
        .map(|(n, (d, sel, reason))| make_item(Category::Plugins, n, d, sel, reason))
        .collect();
    inv.instructions = instructions_map
        .into_iter()
        .map(|(n, d)| make_item(Category::Instructions, n, d, true, None))
        .collect();

    inv.incompatible_plugins_count = inv.plugins.iter().filter(|p| !p.selectable).count();
    inv.duplicate_conflict_count = inv
        .skills
        .iter()
        .chain(inv.agents.iter())
        .chain(inv.mcp.iter())
        .chain(inv.plugins.iter())
        .chain(inv.instructions.iter())
        .filter(|i| i.has_conflict)
        .count();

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
            fs::create_dir_all(dir.join("skills/s")).unwrap();
            fs::write(
                dir.join(".claude-plugin/plugin.json"),
                format!(r#"{{"name":"{name}","version":"1.0.0"}}"#),
            )
            .unwrap();
            fs::write(
                dir.join("skills/s/SKILL.md"),
                format!("---\nname: s\ndescription: Skill from {name}\n---\nOk\n"),
            )
            .unwrap();
        }
        fs::write(
            claude_home.join("CLAUDE.md"),
            "# Claude Global Instructions\nUse strict tests.\n",
        )
        .unwrap();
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

        // Verify discover_source_inventory sees all items
        let inv = discover_source_inventory(&opts, &overrides).unwrap();
        assert_eq!(inv.skills.len(), 2);
        assert_eq!(inv.agents.len(), 2);
        assert_eq!(inv.mcp.len(), 2);
        assert_eq!(inv.plugins.len(), 2);
        assert_eq!(inv.instructions.len(), 1);

        // Tick only the `keep-*` items (plus CLAUDE.md)
        opts.selected_items.skills = Some(BTreeSet::from(["keep-skill".to_string()]));
        opts.selected_items.agents = Some(BTreeSet::from(["keep-agent".to_string()]));
        opts.selected_items.mcp = Some(BTreeSet::from(["keep-mcp".to_string()]));
        opts.selected_items.plugins = Some(BTreeSet::from(["keep-plug".to_string()]));
        opts.selected_items.instructions = Some(BTreeSet::from(["CLAUDE.md".to_string()]));

        run_sync_with_overrides(&opts, &overrides).unwrap();

        assert!(agy_global.join("skills/keep-skill/SKILL.md").is_file());
        assert!(!agy_global.join("skills/skip-skill").exists());
        assert!(agy_global.join("agents/keep-agent.md").is_file());
        assert!(!agy_global.join("agents/skip-agent.md").exists());
        assert!(agy_global.join("plugins/keep-plug/plugin.json").is_file());
        assert!(!agy_global.join("plugins/skip-plug").exists());
        assert!(agy_global.join("AGENTS.md").is_file());
        let mcp_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(agy_global.join("mcp_config.json")).unwrap())
                .unwrap();
        assert!(mcp_json["mcpServers"]["keep-mcp"].is_object());
        assert!(mcp_json["mcpServers"].get("skip-mcp").is_none());
    }
}
