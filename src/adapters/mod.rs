pub mod agy;
pub mod claude;
pub mod codex;
pub mod opencode;
pub mod pi;
pub mod plugins;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_yaml::Mapping;
use walkdir::WalkDir;

use crate::adapters::plugins::ReadPluginsResult;
use crate::cli::{AgentLayout, Category};
use crate::error::SyncError;
use crate::frontmatter::{
    get_str, get_val, insert_str, parse_markdown, parse_string_or_list, serialize_markdown,
    synthesize_description_from_body,
};
use crate::fs_utils::{
    atomic_write, copy_dir_recursive_with_override, hash_bytes, hash_directory_with_override,
    is_same_path,
};
use crate::model::{
    CanonicalAgent, CanonicalInstruction, CanonicalMcpServer, CanonicalPlugin, CanonicalSkill,
    CategoryReport, Harness, ItemAction, ItemOutcome, OpenCodeSchema,
};
use crate::paths::HarnessPaths;
use crate::state::{ManagedAgent, ManagedInstruction, ManagedMcp, ManagedSkill, SyncManifest};
use crate::status::DiagnosticIssue;

/// Options passed when reading from a source harness.
#[derive(Debug, Clone, Default)]
pub struct AdapterReadOptions {
    pub include_local_mcp: bool,
    pub include_commands: bool,
    pub include_synced_skills: bool,
    pub include_disabled_plugins: bool,
    pub include_builtin_plugins: bool,
}

/// Per-category item names explicitly confirmed by the user to overwrite existing target items.
#[derive(Debug, Clone, Default)]
pub struct ConfirmedOverwrites {
    pub skills: BTreeSet<String>,
    pub agents: BTreeSet<String>,
    pub mcp: BTreeSet<String>,
    pub plugins: BTreeSet<String>,
    pub instructions: BTreeSet<String>,
}

/// Options passed when writing to a target harness.
#[derive(Debug, Clone)]
pub struct AdapterWriteOptions {
    pub dry_run: bool,
    pub force: bool,
    pub prune: bool,
    pub also_cli_skills: bool,
    pub agent_layout: AgentLayout,
    pub map_tools: bool,
    pub bridge_sse: bool,
    pub expand_env: bool,
    pub raw_skills: bool,
    pub opencode_schema: OpenCodeSchema,
    /// When `true` (used during `--clean --dry-run` preview), treat target configs as empty
    /// because `--clean` would wipe them before syncing.
    pub assume_empty_target: bool,
    /// Specific colliding item names the user reviewed and confirmed to overwrite.
    pub confirmed_overwrites: ConfirmedOverwrites,
    /// When `true` (used by the interactive TUI), even previously managed modified target items
    /// require explicit confirmation in `confirmed_overwrites` (or `--force`) before overwriting.
    pub require_explicit_overwrite_confirm: bool,
}

impl Default for AdapterWriteOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            force: false,
            prune: false,
            also_cli_skills: false,
            agent_layout: AgentLayout::Flat,
            map_tools: false,
            bridge_sse: false,
            expand_env: false,
            raw_skills: false,
            opencode_schema: OpenCodeSchema::V2,
            assume_empty_target: false,
            confirmed_overwrites: ConfirmedOverwrites::default(),
            require_explicit_overwrite_confirm: false,
        }
    }
}

impl AdapterWriteOptions {
    /// Determine whether an existing differing target item may be overwritten.
    pub fn can_overwrite(&self, is_managed: bool, confirmed: bool) -> bool {
        self.force || confirmed || (is_managed && !self.require_explicit_overwrite_confirm)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReadSkillsResult {
    pub skills: BTreeMap<String, CanonicalSkill>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ReadAgentsResult {
    pub agents: BTreeMap<String, CanonicalAgent>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ReadMcpResult {
    pub servers: BTreeMap<String, CanonicalMcpServer>,
    pub used_local_scope: bool,
    pub home_local_count: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ReadInstructionsResult {
    pub instructions: BTreeMap<String, CanonicalInstruction>,
    pub warnings: Vec<String>,
}

/// Uniform adapter interface implemented by every supported harness (`claude`, `agy`, `codex`, `pi`, `opencode`).
pub trait HarnessAdapter {
    fn harness(&self) -> Harness;

    fn read_skills(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadSkillsResult, SyncError>;

    /// Render a `CanonicalSkill` into `SKILL.md` bytes suitable for this target harness.
    fn render_skill_md(
        &self,
        skill: &CanonicalSkill,
        opts: &AdapterWriteOptions,
    ) -> Result<(Vec<u8>, Vec<String>), SyncError>;

    fn read_agents(&self, paths: &HarnessPaths) -> Result<ReadAgentsResult, SyncError>;

    fn write_agents(
        &self,
        agents: &BTreeMap<String, CanonicalAgent>,
        paths: &HarnessPaths,
        manifest: &mut SyncManifest,
        opts: &AdapterWriteOptions,
    ) -> Result<CategoryReport, SyncError>;

    fn read_mcp(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadMcpResult, SyncError>;

    fn write_mcp(
        &self,
        servers: &BTreeMap<String, CanonicalMcpServer>,
        paths: &HarnessPaths,
        manifest: &mut SyncManifest,
        opts: &AdapterWriteOptions,
    ) -> Result<CategoryReport, SyncError>;

    /// Inspect existing agent names in target (for `status`).
    fn list_target_agent_names(&self, paths: &HarnessPaths) -> BTreeSet<String>;

    /// Render a single agent to its target bytes & target file path (for `status` drift comparison).
    fn preview_agent_target(
        &self,
        agent: &CanonicalAgent,
        paths: &HarnessPaths,
        opts: &AdapterWriteOptions,
    ) -> Result<(PathBuf, Vec<u8>), SyncError>;

    /// Inspect existing MCP server entries as normalized JSON/string bytes (for `status` drift comparison).
    fn read_target_mcp_hashes(
        &self,
        paths: &HarnessPaths,
    ) -> Result<BTreeMap<String, String>, SyncError>;

    /// Render a canonical MCP server to its target hash (for `status` drift comparison; `None` if unsupported).
    fn preview_mcp_hash(
        &self,
        server: &CanonicalMcpServer,
        opts: &AdapterWriteOptions,
    ) -> Result<Option<String>, SyncError>;

    /// Validate harness config files for `doctor`.
    fn doctor_validate(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
        issues: &mut Vec<DiagnosticIssue>,
    ) -> Result<(), SyncError>;

    /// Inspect existing MCP servers in the target config file for `--clean`.
    /// Returns `(effective_mcp_file, sorted_server_names, optional_shared_file_note)`.
    fn list_cleanable_mcp_servers(
        &self,
        paths: &HarnessPaths,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError>;

    /// Force-remove ALL MCP server entries from the target config file while preserving
    /// unrelated settings in shared config files. Returns sorted names of removed servers.
    fn clear_all_mcp_servers(
        &self,
        paths: &HarnessPaths,
        dry_run: bool,
    ) -> Result<Vec<String>, SyncError>;

    /// Read installed plugins from this source harness.
    fn read_plugins(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadPluginsResult, SyncError>;

    /// Clone/sync canonical plugins into this target harness.
    fn write_plugins(
        &self,
        plugins: &BTreeMap<String, CanonicalPlugin>,
        src_paths: &HarnessPaths,
        dst_paths: &HarnessPaths,
        manifest: &mut SyncManifest,
        opts: &AdapterWriteOptions,
    ) -> Result<CategoryReport, SyncError>;

    /// Inspect existing installed plugin names in target (for `status`).
    fn list_target_plugin_names(&self, paths: &HarnessPaths) -> BTreeSet<String>;

    /// Inspect existing plugins in target for `--clean`.
    /// Returns `(effective_plugins_path, sorted_plugin_names, optional_shared_file_note)`.
    fn list_cleanable_plugins(
        &self,
        paths: &HarnessPaths,
        include_builtin: bool,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError>;

    /// Force-remove existing plugins from target while preserving unrelated settings (and built-ins
    /// unless `include_builtin` is true). Returns sorted names of removed plugins.
    fn clear_all_plugins(
        &self,
        paths: &HarnessPaths,
        include_builtin: bool,
        dry_run: bool,
    ) -> Result<Vec<String>, SyncError>;

    /// Inspect whether `plugin` already exists at `dst_paths` and whether its contents match.
    /// Returns `Some((target_path, matches_desired, target_summary))` when present.
    fn inspect_target_plugin(
        &self,
        plugin: &CanonicalPlugin,
        dst_paths: &HarnessPaths,
        opts: &AdapterWriteOptions,
    ) -> Result<Option<(PathBuf, bool, String)>, SyncError>;

    /// Read harness instruction / rules files (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`).
    fn read_instructions(&self, paths: &HarnessPaths) -> Result<ReadInstructionsResult, SyncError> {
        read_instructions_from_candidates(paths)
    }

    /// Write harness instruction / rules files into `dst_paths.instructions_file`.
    fn write_instructions(
        &self,
        instructions: &BTreeMap<String, CanonicalInstruction>,
        src_paths: &HarnessPaths,
        dst_paths: &HarnessPaths,
        manifest: &mut SyncManifest,
        opts: &AdapterWriteOptions,
    ) -> Result<CategoryReport, SyncError> {
        apply_instructions_sync(instructions, src_paths, dst_paths, manifest, opts)
    }
}

/// Construct the adapter for a given harness.
pub fn adapter_for(harness: Harness) -> Box<dyn HarnessAdapter> {
    match harness {
        Harness::Claude => Box::new(claude::ClaudeAdapter),
        Harness::Agy => Box::new(agy::AgyAdapter),
        Harness::Codex => Box::new(codex::CodexAdapter),
        Harness::Pi => Box::new(pi::PiAdapter),
        Harness::Opencode => Box::new(opencode::OpenCodeAdapter),
    }
}

// ============================================================================
// Shared Discovery, Conversion, and Non-Destructive Sync Engines
// ============================================================================

/// Standard Agent Skills frontmatter keys accepted across all Agent Skills harnesses.
pub const STANDARD_SKILL_KEYS: &[&str] = &[
    "name",
    "description",
    "license",
    "compatibility",
    "metadata",
];

/// Parse a `SKILL.md` file into a `CanonicalSkill`.
pub fn parse_canonical_skill(
    dir_name: &str,
    raw_md: &str,
    bundle_dir: Option<PathBuf>,
    from_legacy_command: bool,
) -> Result<CanonicalSkill, SyncError> {
    let mut warnings = Vec::new();
    let parsed = match parse_markdown(raw_md) {
        Ok(p) => p,
        Err(e) => {
            warnings.push(format!(
                "Skill '{dir_name}': frontmatter YAML parse error ({e}); synthesizing clean metadata"
            ));
            return Ok(CanonicalSkill {
                name: dir_name.to_string(),
                description: synthesize_description_from_body(raw_md, dir_name),
                body: raw_md.to_string(),
                license: None,
                compatibility: None,
                metadata: None,
                disable_model_invocation: None,
                allowed_tools: None,
                bundle_dir,
                raw_skill_md: raw_md.to_string(),
                from_legacy_command,
                source_warnings: warnings,
            });
        }
    };

    let fm = parsed.frontmatter.unwrap_or_default();
    let resolved_name = get_str(&fm, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(dir_name)
        .to_string();

    let raw_desc = get_str(&fm, "description")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let when_to_use = get_str(&fm, "when_to_use")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let description = match (raw_desc, when_to_use) {
        (Some(d), Some(w)) => format!("{d} {w}"),
        (Some(d), None) => d.to_string(),
        (None, Some(w)) => w.to_string(),
        (None, None) => {
            let synth = synthesize_description_from_body(&parsed.body, &resolved_name);
            warnings.push(format!(
                "Skill '{dir_name}': missing 'description' frontmatter; synthesized from body"
            ));
            synth
        }
    };

    let license = get_str(&fm, "license").map(|s| s.to_string());
    let compatibility = get_str(&fm, "compatibility").map(|s| s.to_string());
    let metadata = get_val(&fm, "metadata").cloned();
    let disable_model_invocation =
        get_val(&fm, "disable-model-invocation").and_then(|v| v.as_bool());
    let allowed_tools = get_val(&fm, "allowed-tools").map(|v| parse_string_or_list(v, true));

    Ok(CanonicalSkill {
        name: resolved_name,
        description,
        body: parsed.body,
        license,
        compatibility,
        metadata,
        disable_model_invocation,
        allowed_tools,
        bundle_dir,
        raw_skill_md: raw_md.to_string(),
        from_legacy_command,
        source_warnings: warnings,
    })
}

/// Discover standard `<dir>/<skill-name>/SKILL.md` directories (following symlinks, skipping dotfiles
/// and optional reserved names).
pub fn discover_standard_skill_dirs(
    skills_dir: &Path,
    skip_names: &[&str],
    out: &mut BTreeMap<String, CanonicalSkill>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    if !skills_dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(skills_dir)
        .map_err(|e| SyncError::io(skills_dir, e))?
        .filter_map(|e| e.ok().map(|de| de.path()))
        .collect();
    entries.sort();

    for entry_path in entries {
        let Some(dir_name) = entry_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
        else {
            continue;
        };
        if dir_name.starts_with('.') {
            continue;
        }
        if skip_names
            .iter()
            .any(|skip| dir_name.eq_ignore_ascii_case(skip))
        {
            continue;
        }
        let Ok(meta) = fs::metadata(&entry_path) else {
            warnings.push(format!(
                "Skipped unreadable or broken symlink skill entry: {}",
                entry_path.display()
            ));
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let skill_md = entry_path.join("SKILL.md");
        if !skill_md.is_file() {
            warnings.push(format!(
                "Skipped skill folder '{}' without SKILL.md",
                entry_path.display()
            ));
            continue;
        }
        if out.contains_key(&dir_name) {
            continue;
        }
        let raw_md = fs::read_to_string(&skill_md).map_err(|e| SyncError::io(&skill_md, e))?;
        let skill = parse_canonical_skill(&dir_name, &raw_md, Some(entry_path), false)?;
        out.insert(dir_name, skill);
    }
    Ok(())
}

/// Discover single-file legacy commands / prompt templates (`commands/**/*.md` or `prompts/*.md`).
pub fn discover_legacy_commands_as_skills(
    commands_dir: &Path,
    out: &mut BTreeMap<String, CanonicalSkill>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    if !commands_dir.is_dir() {
        return Ok(());
    }
    let mut cmd_files: Vec<PathBuf> = WalkDir::new(commands_dir)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
        .collect();
    cmd_files.sort();

    for file_path in cmd_files {
        let Ok(rel) = file_path.strip_prefix(commands_dir) else {
            continue;
        };
        let rel_no_ext = rel.with_extension("");
        let cmd_name = rel_no_ext
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("-");
        if cmd_name.is_empty() || cmd_name.starts_with('.') {
            continue;
        }
        if out.contains_key(&cmd_name) {
            warnings.push(format!(
                "Legacy command '{cmd_name}' shadowed by existing skill with the same name; keeping skill"
            ));
            continue;
        }
        let raw_md = fs::read_to_string(&file_path).map_err(|e| SyncError::io(&file_path, e))?;
        let skill = parse_canonical_skill(&cmd_name, &raw_md, None, true)?;
        out.insert(cmd_name, skill);
    }
    Ok(())
}

/// Render a standard Agent Skills `SKILL.md` (`name`, `description`, `license`, `compatibility`, `metadata`,
/// optionally `disable-model-invocation` & `allowed-tools`).
pub fn render_standard_skill_md(
    skill: &CanonicalSkill,
    raw_skills: bool,
    allow_disable_model_invocation: bool,
    allow_allowed_tools: bool,
) -> Result<(Vec<u8>, Vec<String>), SyncError> {
    let mut warnings = skill.source_warnings.clone();

    if raw_skills {
        if let Ok(parsed) = parse_markdown(&skill.raw_skill_md) {
            let has_desc = parsed
                .frontmatter
                .as_ref()
                .and_then(|fm| get_str(fm, "description"))
                .is_some_and(|s| !s.trim().is_empty());
            if !has_desc {
                warnings.push(format!(
                    "Skill '{}' (--raw-skills): missing 'description' frontmatter",
                    skill.name
                ));
            }
        }
        return Ok((skill.raw_skill_md.as_bytes().to_vec(), warnings));
    }

    let mut out_fm = Mapping::new();
    insert_str(&mut out_fm, "name", &skill.name);
    insert_str(&mut out_fm, "description", &skill.description);
    if let Some(ref lic) = skill.license {
        insert_str(&mut out_fm, "license", lic);
    }
    if let Some(ref compat) = skill.compatibility {
        insert_str(&mut out_fm, "compatibility", compat);
    }
    if let Some(ref meta) = skill.metadata {
        out_fm.insert(
            serde_yaml::Value::String("metadata".to_string()),
            meta.clone(),
        );
    }
    if allow_disable_model_invocation {
        if let Some(dmi) = skill.disable_model_invocation {
            out_fm.insert(
                serde_yaml::Value::String("disable-model-invocation".to_string()),
                serde_yaml::Value::Bool(dmi),
            );
        }
    }
    if allow_allowed_tools {
        if let Some(ref tools) = skill.allowed_tools {
            if !tools.is_empty() {
                insert_str(&mut out_fm, "allowed-tools", tools.join(" "));
            }
        }
    }

    let serialized = serialize_markdown(&out_fm, &skill.body)?;
    Ok((serialized.into_bytes(), warnings))
}

/// Apply skills sync from canonical skills into target harness skills directory with:
/// - Same-path guard (prevents deleting shared `.agents/skills/` when syncing `agy <-> codex`!)
/// - Non-destructive ownership & conflict protection
/// - Idempotency via deterministic directory hashing
/// - Safe `--prune` (only deletes previously managed skills)
/// - Optional Antigravity CLI skill mirroring (`--also-cli-skills`)
#[allow(clippy::too_many_arguments)]
pub fn apply_skills_sync(
    skills: &BTreeMap<String, CanonicalSkill>,
    src_paths: &HarnessPaths,
    dst_paths: &HarnessPaths,
    target_adapter: &dyn HarnessAdapter,
    manifest: &mut SyncManifest,
    opts: &AdapterWriteOptions,
) -> Result<CategoryReport, SyncError> {
    let mut report = CategoryReport::default();

    // CRITICAL same-path protection (e.g. `agy <-> codex` project scope both use `.agents/skills/`)
    if is_same_path(&src_paths.skills_dir, &dst_paths.skills_dir) {
        for name in skills.keys() {
            report.items.push(ItemOutcome {
                name: name.clone(),
                action: ItemAction::Unchanged,
                detail: Some(format!(
                    "shared skills directory ({}); no copy needed",
                    dst_paths.skills_dir.display()
                )),
            });
        }
        return Ok(report);
    }

    let also_cli_skills_dir =
        if dst_paths.harness == Harness::Agy && dst_paths.is_global && opts.also_cli_skills {
            dst_paths.cli_skills_dir.as_deref()
        } else {
            None
        };

    let mut active_names = HashSet::new();

    for (folder_name, skill) in skills {
        let (skill_md_bytes, render_warnings) = target_adapter.render_skill_md(skill, opts)?;
        report.warnings.extend(render_warnings);

        let desired_hash = match &skill.bundle_dir {
            Some(dir_path) => {
                hash_directory_with_override(dir_path, Some(("SKILL.md", &skill_md_bytes)))?
            }
            None => hash_bytes(&skill_md_bytes),
        };

        active_names.insert(folder_name.clone());
        let target_dir = dst_paths.skills_dir.join(folder_name);
        let is_managed = manifest.skills.contains_key(folder_name);
        let target_exists = !opts.assume_empty_target && target_dir.exists();

        if !target_exists {
            if !opts.dry_run {
                write_canonical_skill_bundle(
                    skill,
                    &target_dir,
                    &skill_md_bytes,
                    &mut report.warnings,
                )?;
                if let Some(cli_dir) = also_cli_skills_dir {
                    let cli_target = cli_dir.join(folder_name);
                    if cli_target.exists() {
                        let _ = fs::remove_dir_all(&cli_target);
                    }
                    write_canonical_skill_bundle(
                        skill,
                        &cli_target,
                        &skill_md_bytes,
                        &mut report.warnings,
                    )?;
                }
                manifest
                    .skills
                    .insert(folder_name.clone(), ManagedSkill { hash: desired_hash });
            }
            report.items.push(ItemOutcome {
                name: folder_name.clone(),
                action: ItemAction::Created,
                detail: skill
                    .from_legacy_command
                    .then(|| "converted from legacy command".to_string()),
            });
        } else {
            let existing_hash = hash_directory_with_override(&target_dir, None)?;
            let already_matches = existing_hash == desired_hash
                || (skill.bundle_dir.is_none()
                    && target_dir.join("SKILL.md").is_file()
                    && fs::read(target_dir.join("SKILL.md"))
                        .map(|b| hash_bytes(&b) == desired_hash)
                        .unwrap_or(false));

            let confirmed = opts.confirmed_overwrites.skills.contains(folder_name);
            if already_matches {
                if is_managed && !opts.dry_run {
                    manifest
                        .skills
                        .insert(folder_name.clone(), ManagedSkill { hash: desired_hash });
                }
                if let Some(cli_dir) = also_cli_skills_dir {
                    if !opts.dry_run {
                        let cli_target = cli_dir.join(folder_name);
                        if !cli_target.exists()
                            || hash_directory_with_override(&cli_target, None)
                                .ok()
                                .as_deref()
                                != Some(&existing_hash)
                        {
                            if cli_target.exists() {
                                let _ = fs::remove_dir_all(&cli_target);
                            }
                            write_canonical_skill_bundle(
                                skill,
                                &cli_target,
                                &skill_md_bytes,
                                &mut report.warnings,
                            )?;
                        }
                    }
                }
                report.items.push(ItemOutcome {
                    name: folder_name.clone(),
                    action: ItemAction::Unchanged,
                    detail: None,
                });
            } else if opts.can_overwrite(is_managed, confirmed) {
                if !opts.dry_run {
                    fs::remove_dir_all(&target_dir).map_err(|e| SyncError::io(&target_dir, e))?;
                    write_canonical_skill_bundle(
                        skill,
                        &target_dir,
                        &skill_md_bytes,
                        &mut report.warnings,
                    )?;
                    if let Some(cli_dir) = also_cli_skills_dir {
                        let cli_target = cli_dir.join(folder_name);
                        if cli_target.exists() {
                            let _ = fs::remove_dir_all(&cli_target);
                        }
                        write_canonical_skill_bundle(
                            skill,
                            &cli_target,
                            &skill_md_bytes,
                            &mut report.warnings,
                        )?;
                    }
                    manifest
                        .skills
                        .insert(folder_name.clone(), ManagedSkill { hash: desired_hash });
                }
                report.items.push(ItemOutcome {
                    name: folder_name.clone(),
                    action: ItemAction::Updated,
                    detail: if !is_managed && opts.force {
                        Some("adopted existing skill via --force".to_string())
                    } else if confirmed && (!is_managed || opts.require_explicit_overwrite_confirm)
                    {
                        Some("overwrote existing skill (user confirmed)".to_string())
                    } else {
                        None
                    },
                });
            } else {
                let msg = format!(
                    "Skill '{folder_name}' already exists in {} and was not confirmed for overwrite; confirm overwrite or pass --force",
                    dst_paths.skills_dir.display()
                );
                report.warnings.push(msg.clone());
                report.items.push(ItemOutcome {
                    name: folder_name.clone(),
                    action: ItemAction::SkippedConflict,
                    detail: Some(msg),
                });
            }
        }
    }

    if opts.prune && !opts.assume_empty_target {
        let to_prune: Vec<String> = manifest
            .skills
            .keys()
            .filter(|k| !active_names.contains(*k))
            .cloned()
            .collect();
        for name in to_prune {
            let target_dir = dst_paths.skills_dir.join(&name);
            if !opts.dry_run {
                if target_dir.exists() {
                    fs::remove_dir_all(&target_dir).map_err(|e| SyncError::io(&target_dir, e))?;
                }
                if let Some(cli_dir) = also_cli_skills_dir {
                    let cli_target = cli_dir.join(&name);
                    if cli_target.exists() {
                        let _ = fs::remove_dir_all(&cli_target);
                    }
                }
                manifest.skills.remove(&name);
            }
            report.items.push(ItemOutcome {
                name,
                action: ItemAction::Pruned,
                detail: None,
            });
        }
    }

    Ok(report)
}

fn write_canonical_skill_bundle(
    skill: &CanonicalSkill,
    target_dir: &Path,
    skill_md_bytes: &[u8],
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    match &skill.bundle_dir {
        Some(dir_path) => copy_dir_recursive_with_override(
            dir_path,
            target_dir,
            Some(("SKILL.md", skill_md_bytes)),
            warnings,
        ),
        None => {
            fs::create_dir_all(target_dir).map_err(|e| SyncError::io(target_dir, e))?;
            atomic_write(&target_dir.join("SKILL.md"), skill_md_bytes)
        }
    }
}

/// Shared non-destructive agent file writer for file-per-agent harnesses (`claude`, `agy`, `codex`, `pi`, `opencode`).
#[allow(clippy::too_many_arguments)]
pub fn apply_agent_files_sync<F>(
    agents: &BTreeMap<String, CanonicalAgent>,
    agents_dir: &Path,
    extension: &str,
    supports_dir_layout: bool,
    manifest: &mut SyncManifest,
    opts: &AdapterWriteOptions,
    mut render_fn: F,
) -> Result<CategoryReport, SyncError>
where
    F: FnMut(&CanonicalAgent) -> Result<(Vec<u8>, Vec<String>), SyncError>,
{
    let mut report = CategoryReport::default();
    let effective_layout = if supports_dir_layout {
        opts.agent_layout
    } else {
        AgentLayout::Flat
    };

    let target_path_for = |name: &str, layout: AgentLayout| -> PathBuf {
        match layout {
            AgentLayout::Flat => agents_dir.join(format!("{name}.{extension}")),
            AgentLayout::Dir => agents_dir.join(name).join(format!("agent.{extension}")),
        }
    };

    let remove_at_layout = |name: &str, layout: AgentLayout| -> Result<(), SyncError> {
        match layout {
            AgentLayout::Flat => {
                let p = agents_dir.join(format!("{name}.{extension}"));
                if p.is_file() {
                    fs::remove_file(&p).map_err(|e| SyncError::io(&p, e))?;
                }
            }
            AgentLayout::Dir => {
                let d = agents_dir.join(name);
                if d.is_dir() {
                    fs::remove_dir_all(&d).map_err(|e| SyncError::io(&d, e))?;
                }
            }
        }
        Ok(())
    };

    let mut active_names = HashSet::new();

    for (name, agent) in agents {
        let (desired_bytes, conv_warnings) = render_fn(agent)?;
        report.warnings.extend(conv_warnings);
        let desired_hash = hash_bytes(&desired_bytes);
        active_names.insert(name.clone());

        let target_path = target_path_for(name, effective_layout);
        let prev_managed = manifest.agents.get(name).cloned();
        let is_managed = prev_managed.is_some();

        let alt_layout = match effective_layout {
            AgentLayout::Flat => AgentLayout::Dir,
            AgentLayout::Dir => AgentLayout::Flat,
        };
        let alt_path = if supports_dir_layout {
            Some(target_path_for(name, alt_layout))
        } else {
            None
        };
        let alt_exists = !opts.assume_empty_target && alt_path.as_ref().is_some_and(|p| p.exists());
        let layout_changed = !opts.assume_empty_target
            && prev_managed
                .as_ref()
                .is_some_and(|m| m.layout != effective_layout);
        let target_exists = !opts.assume_empty_target && target_path.exists();

        let confirmed = opts.confirmed_overwrites.agents.contains(name);

        if !target_exists && (!alt_exists || layout_changed) {
            if !opts.dry_run {
                if let Some(ref prev) = prev_managed {
                    if prev.layout != effective_layout {
                        remove_at_layout(name, prev.layout)?;
                    }
                }
                atomic_write(&target_path, &desired_bytes)?;
                manifest.agents.insert(
                    name.clone(),
                    ManagedAgent {
                        hash: desired_hash,
                        layout: effective_layout,
                    },
                );
            }
            report.items.push(ItemOutcome {
                name: name.clone(),
                action: if layout_changed {
                    ItemAction::Updated
                } else {
                    ItemAction::Created
                },
                detail: layout_changed.then(|| format!("migrated layout to {effective_layout:?}")),
            });
        } else if target_path.is_file() {
            let existing_bytes =
                fs::read(&target_path).map_err(|e| SyncError::io(&target_path, e))?;
            let existing_hash = hash_bytes(&existing_bytes);

            if existing_hash == desired_hash && !layout_changed {
                if is_managed && !opts.dry_run {
                    manifest.agents.insert(
                        name.clone(),
                        ManagedAgent {
                            hash: desired_hash,
                            layout: effective_layout,
                        },
                    );
                }
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::Unchanged,
                    detail: None,
                });
            } else if opts.can_overwrite(is_managed, confirmed) {
                if !opts.dry_run {
                    if let Some(ref prev) = prev_managed {
                        if prev.layout != effective_layout {
                            remove_at_layout(name, prev.layout)?;
                        }
                    }
                    atomic_write(&target_path, &desired_bytes)?;
                    manifest.agents.insert(
                        name.clone(),
                        ManagedAgent {
                            hash: desired_hash,
                            layout: effective_layout,
                        },
                    );
                }
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::Updated,
                    detail: if !is_managed && opts.force {
                        Some("adopted existing agent via --force".to_string())
                    } else if confirmed && (!is_managed || opts.require_explicit_overwrite_confirm)
                    {
                        Some("overwrote existing agent (user confirmed)".to_string())
                    } else {
                        None
                    },
                });
            } else {
                let msg = format!(
                    "Agent '{name}' already exists at {} and was not confirmed for overwrite; confirm overwrite or pass --force",
                    target_path.display()
                );
                report.warnings.push(msg.clone());
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::SkippedConflict,
                    detail: Some(msg),
                });
            }
        } else if let Some(ref ap) = alt_path {
            if opts.force || confirmed {
                if !opts.dry_run {
                    remove_at_layout(name, alt_layout)?;
                    atomic_write(&target_path, &desired_bytes)?;
                    manifest.agents.insert(
                        name.clone(),
                        ManagedAgent {
                            hash: desired_hash,
                            layout: effective_layout,
                        },
                    );
                }
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::Updated,
                    detail: Some(if opts.force {
                        "replaced unmanaged alternate-layout agent via --force".to_string()
                    } else {
                        "replaced existing alternate-layout agent (user confirmed)".to_string()
                    }),
                });
            } else {
                let msg = format!(
                    "Agent '{name}' already exists at {} (unmanaged); confirm overwrite or pass --force",
                    ap.display()
                );
                report.warnings.push(msg.clone());
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::SkippedConflict,
                    detail: Some(msg),
                });
            }
        }
    }

    if opts.prune && !opts.assume_empty_target {
        let to_prune: Vec<(String, AgentLayout)> = manifest
            .agents
            .iter()
            .filter(|(k, _)| !active_names.contains(*k))
            .map(|(k, v)| (k.clone(), v.layout))
            .collect();
        for (name, prev_layout) in to_prune {
            if !opts.dry_run {
                remove_at_layout(&name, prev_layout)?;
                manifest.agents.remove(&name);
            }
            report.items.push(ItemOutcome {
                name,
                action: ItemAction::Pruned,
                detail: None,
            });
        }
    }

    Ok(report)
}

/// Shared non-destructive JSON MCP map merger. Mutates `target_servers` in place and returns
/// `(CategoryReport, dirty)`.
pub fn apply_json_mcp_map_merge<F>(
    servers: &BTreeMap<String, CanonicalMcpServer>,
    target_servers: &mut BTreeMap<String, Value>,
    target_file_display: &Path,
    manifest: &mut SyncManifest,
    opts: &AdapterWriteOptions,
    mut convert_fn: F,
) -> Result<(CategoryReport, bool), SyncError>
where
    F: FnMut(&CanonicalMcpServer) -> Result<Result<(Value, Vec<String>), String>, SyncError>,
{
    let mut report = CategoryReport::default();
    let mut converted_names = HashSet::new();
    let mut dirty = false;

    if opts.assume_empty_target {
        target_servers.clear();
    }

    for (name, srv) in servers {
        report.warnings.extend(srv.source_warnings.clone());
        match convert_fn(srv)? {
            Err(skip_reason) => {
                report.warnings.push(skip_reason.clone());
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::SkippedUnsupported,
                    detail: Some(skip_reason),
                });
            }
            Ok((entry, warnings)) => {
                report.warnings.extend(warnings);
                converted_names.insert(name.clone());

                let desired_hash = hash_bytes(&serde_json::to_vec(&entry)?);
                let is_managed = manifest.mcp_servers.contains_key(name);

                match target_servers.get(name) {
                    None => {
                        target_servers.insert(name.clone(), entry);
                        if !opts.dry_run {
                            manifest
                                .mcp_servers
                                .insert(name.clone(), ManagedMcp { hash: desired_hash });
                        }
                        dirty = true;
                        report.items.push(ItemOutcome {
                            name: name.clone(),
                            action: ItemAction::Created,
                            detail: None,
                        });
                    }
                    Some(existing_val) => {
                        let existing_hash = hash_bytes(&serde_json::to_vec(existing_val)?);
                        let confirmed = opts.confirmed_overwrites.mcp.contains(name);
                        if existing_hash == desired_hash {
                            if is_managed && !opts.dry_run {
                                manifest
                                    .mcp_servers
                                    .insert(name.clone(), ManagedMcp { hash: desired_hash });
                            }
                            report.items.push(ItemOutcome {
                                name: name.clone(),
                                action: ItemAction::Unchanged,
                                detail: None,
                            });
                        } else if opts.can_overwrite(is_managed, confirmed) {
                            target_servers.insert(name.clone(), entry);
                            if !opts.dry_run {
                                manifest
                                    .mcp_servers
                                    .insert(name.clone(), ManagedMcp { hash: desired_hash });
                            }
                            dirty = true;
                            report.items.push(ItemOutcome {
                                name: name.clone(),
                                action: ItemAction::Updated,
                                detail: if !is_managed && opts.force {
                                    Some("adopted existing entry via --force".to_string())
                                } else if confirmed
                                    && (!is_managed || opts.require_explicit_overwrite_confirm)
                                {
                                    Some(
                                        "overwrote existing MCP server (user confirmed)"
                                            .to_string(),
                                    )
                                } else {
                                    None
                                },
                            });
                        } else {
                            let msg = format!(
                                "MCP server '{name}' already exists in {} and was not confirmed for overwrite; confirm overwrite or pass --force",
                                target_file_display.display()
                            );
                            report.warnings.push(msg.clone());
                            report.items.push(ItemOutcome {
                                name: name.clone(),
                                action: ItemAction::SkippedConflict,
                                detail: Some(msg),
                            });
                        }
                    }
                }
            }
        }
    }

    if opts.prune && !opts.assume_empty_target {
        let to_prune: Vec<String> = manifest
            .mcp_servers
            .keys()
            .filter(|k| !converted_names.contains(*k) && !servers.contains_key(*k))
            .cloned()
            .collect();
        for name in to_prune {
            if target_servers.remove(&name).is_some() {
                dirty = true;
            }
            if !opts.dry_run {
                manifest.mcp_servers.remove(&name);
            }
            report.items.push(ItemOutcome {
                name,
                action: ItemAction::Pruned,
                detail: None,
            });
        }
    }

    Ok((report, dirty))
}

/// Read instruction / rules file (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `CLAUDE.local.md`) from
/// the highest-priority existing candidate path in `paths.instructions_read_candidates`.
pub fn read_instructions_from_candidates(
    paths: &HarnessPaths,
) -> Result<ReadInstructionsResult, SyncError> {
    let mut res = ReadInstructionsResult::default();
    let mut existing: Vec<PathBuf> = Vec::new();
    for cand in &paths.instructions_read_candidates {
        if cand.is_file() && !existing.iter().any(|p| is_same_path(p, cand)) {
            existing.push(cand.clone());
        }
    }
    let Some(primary) = existing.first() else {
        return Ok(res);
    };
    let content = fs::read_to_string(primary).map_err(|e| SyncError::io(primary, e))?;
    let name = primary
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("AGENTS.md")
        .to_string();
    if existing.len() > 1 {
        let others: Vec<String> = existing[1..]
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        res.warnings.push(format!(
            "Using {} for {} instructions (also found lower-priority file(s): {})",
            primary.display(),
            paths.harness.id(),
            others.join(", ")
        ));
    }
    res.instructions.insert(
        name.clone(),
        CanonicalInstruction {
            name,
            source_path: primary.clone(),
            content,
            source_warnings: Vec::new(),
        },
    );
    Ok(res)
}

/// Sync instruction / rules files (`CLAUDE.md` <-> `AGENTS.md` / `GEMINI.md`) non-destructively with
/// same-path/symlink protection, Antigravity 24 KB limit check, per-item confirmation support, and safe `--prune`.
pub fn apply_instructions_sync(
    instructions: &BTreeMap<String, CanonicalInstruction>,
    src_paths: &HarnessPaths,
    dst_paths: &HarnessPaths,
    manifest: &mut SyncManifest,
    opts: &AdapterWriteOptions,
) -> Result<CategoryReport, SyncError> {
    let mut report = CategoryReport::default();
    let dst_file = &dst_paths.instructions_file;
    let dst_name = dst_file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("AGENTS.md")
        .to_string();

    if instructions.is_empty() && is_same_path(&src_paths.instructions_file, dst_file) {
        return Ok(report);
    }

    let mut active_dst_names = HashSet::new();

    for (src_name, instr) in instructions {
        report.warnings.extend(instr.source_warnings.clone());

        if is_same_path(&instr.source_path, dst_file) {
            active_dst_names.insert(dst_name.clone());
            report.items.push(ItemOutcome {
                name: dst_name.clone(),
                action: ItemAction::Unchanged,
                detail: Some(format!(
                    "shared instructions file ({}); no copy needed",
                    dst_file.display()
                )),
            });
            continue;
        }

        if dst_paths.harness == Harness::Agy && instr.content.len() > 24_000 {
            report.warnings.push(format!(
                "Instruction file '{}' is {} bytes; Antigravity caps rule files at 24,000 bytes (24 KB) and truncates excess lines",
                dst_file.display(),
                instr.content.len()
            ));
        }

        let desired_bytes = instr.content.as_bytes();
        let desired_hash = hash_bytes(desired_bytes);
        active_dst_names.insert(dst_name.clone());

        let is_managed = manifest.instructions.contains_key(&dst_name);
        let target_exists = !opts.assume_empty_target && dst_file.is_file();
        let confirmed = opts.confirmed_overwrites.instructions.contains(src_name)
            || opts.confirmed_overwrites.instructions.contains(&dst_name);
        let outcome_name = if src_name == &dst_name {
            dst_name.clone()
        } else {
            format!("{src_name} -> {dst_name}")
        };

        if !target_exists {
            if !opts.dry_run {
                atomic_write(dst_file, desired_bytes)?;
                manifest
                    .instructions
                    .insert(dst_name.clone(), ManagedInstruction { hash: desired_hash });
            }
            report.items.push(ItemOutcome {
                name: outcome_name,
                action: ItemAction::Created,
                detail: Some(dst_file.display().to_string()),
            });
        } else {
            let existing_bytes = fs::read(dst_file).map_err(|e| SyncError::io(dst_file, e))?;
            let existing_hash = hash_bytes(&existing_bytes);
            if existing_hash == desired_hash {
                if is_managed && !opts.dry_run {
                    manifest
                        .instructions
                        .insert(dst_name.clone(), ManagedInstruction { hash: desired_hash });
                }
                report.items.push(ItemOutcome {
                    name: outcome_name,
                    action: ItemAction::Unchanged,
                    detail: None,
                });
            } else if opts.can_overwrite(is_managed, confirmed) {
                if !opts.dry_run {
                    atomic_write(dst_file, desired_bytes)?;
                    manifest
                        .instructions
                        .insert(dst_name.clone(), ManagedInstruction { hash: desired_hash });
                }
                report.items.push(ItemOutcome {
                    name: outcome_name,
                    action: ItemAction::Updated,
                    detail: if !is_managed && opts.force {
                        Some("adopted existing instructions file via --force".to_string())
                    } else if confirmed && (!is_managed || opts.require_explicit_overwrite_confirm)
                    {
                        Some("overwrote existing instructions file (user confirmed)".to_string())
                    } else {
                        Some(dst_file.display().to_string())
                    },
                });
            } else {
                let msg = format!(
                    "Instruction file '{}' already exists at {} and was not confirmed for overwrite; confirm overwrite or pass --force",
                    dst_name,
                    dst_file.display()
                );
                report.warnings.push(msg.clone());
                report.items.push(ItemOutcome {
                    name: outcome_name,
                    action: ItemAction::SkippedConflict,
                    detail: Some(msg),
                });
            }
        }
    }

    if opts.prune && !opts.assume_empty_target {
        let to_prune: Vec<String> = manifest
            .instructions
            .keys()
            .filter(|k| !active_dst_names.contains(*k))
            .cloned()
            .collect();
        for name in to_prune {
            if !opts.dry_run {
                if let Ok(meta) = fs::symlink_metadata(dst_file) {
                    if meta.file_type().is_symlink() || meta.is_file() {
                        fs::remove_file(dst_file).map_err(|e| SyncError::io(dst_file, e))?;
                    }
                }
                manifest.instructions.remove(&name);
            }
            report.items.push(ItemOutcome {
                name,
                action: ItemAction::Pruned,
                detail: None,
            });
        }
    }

    Ok(report)
}

/// Build an `npx -y mcp-remote <url> [--header K: V ...]` stdio JSON entry for bridging legacy SSE.
pub fn sse_bridge_stdio_args(url: &str, headers: &BTreeMap<String, String>) -> Vec<String> {
    let mut args = vec!["-y".to_string(), "mcp-remote".to_string(), url.to_string()];
    for (hk, hv) in headers {
        args.push("--header".to_string());
        args.push(format!("{hk}: {hv}"));
    }
    args
}

/// Validate agent identifier rules (shared across harnesses).
pub fn validate_agent_name(name: &str) -> Option<&'static str> {
    if name.starts_with('-') {
        return Some("agent name must not start with '-'");
    }
    if name.contains(':') {
        return Some("agent name must not contain ':'");
    }
    if name.len() > 256 {
        return Some("agent name exceeds 256 characters");
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Some("agent name must not contain path separators");
    }
    None
}

/// List skill directory names under a skills folder (1 level deep, following symlinks).
pub fn list_skill_dir_names(skills_dir: &Path) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let Ok(rd) = fs::read_dir(skills_dir) else {
        return set;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if fs::metadata(&path).is_ok_and(|m| m.is_dir()) && path.join("SKILL.md").is_file() {
            set.insert(name.to_string());
        }
    }
    set
}

/// Helper to read a JSON file into a `Map<String, Value>` (returns empty map if missing).
pub fn read_json_object_or_empty(path: &Path) -> Result<Map<String, Value>, SyncError> {
    if !path.is_file() {
        return Ok(Map::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| SyncError::io(path, e))?;
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_str(&raw).map_err(|e| SyncError::json_parse(path, e))?;
    match val {
        Value::Object(m) => Ok(m),
        _ => Err(SyncError::InvalidArgument(format!(
            "JSON config {} root must be an object",
            path.display()
        ))),
    }
}

/// Helper to write a JSON object with deterministic sorted top-level keys atomically.
pub fn write_sorted_json_object(path: &Path, map: Map<String, Value>) -> Result<(), SyncError> {
    let sorted: BTreeMap<String, Value> = map.into_iter().collect();
    let mut bytes = serde_json::to_vec_pretty(&sorted)?;
    bytes.push(b'\n');
    atomic_write(path, &bytes)
}

// ============================================================================
// Force-Clean Before Sync (`--clean` / `--force-clean`)
// ============================================================================

/// Preview of everything `--clean` will remove in one `(target_harness, scope)`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScopeCleanPlan {
    pub scope: String,
    pub target_root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_dir: Option<PathBuf>,
    pub skills: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_shared_skip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cli_skills_dir: Option<PathBuf>,
    pub cli_skills: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_dir: Option<PathBuf>,
    pub agents: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_shared_skip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_file: Option<PathBuf>,
    pub mcp_servers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_shared_skip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_shared_file_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins_dir: Option<PathBuf>,
    #[serde(default)]
    pub plugins: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins_shared_skip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins_shared_file_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_file: Option<PathBuf>,
    #[serde(default)]
    pub instructions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_shared_skip: Option<String>,
}

/// Consolidated `--clean` plan for one target harness across all selected scopes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessCleanPlan {
    pub harness: Harness,
    pub scopes: Vec<ScopeCleanPlan>,
}

/// Record of configs removed (or previewed for removal) before syncing one scope.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScopeCleanReport {
    pub dry_run: bool,
    pub removed_skills: Vec<String>,
    pub removed_cli_skills: Vec<String>,
    pub removed_agents: Vec<String>,
    pub removed_mcp_servers: Vec<String>,
    #[serde(default)]
    pub removed_plugins: Vec<String>,
    #[serde(default)]
    pub removed_instructions: Vec<String>,
    pub warnings: Vec<String>,
}

/// List sorted non-hidden entry names inside `dir`, skipping any names in `skip_names`.
pub fn list_cleanable_dir_entries(
    dir: &Path,
    skip_names: &[&str],
) -> Result<Vec<String>, SyncError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    let rd = fs::read_dir(dir).map_err(|e| SyncError::io(dir, e))?;
    for entry in rd {
        let entry = entry.map_err(|e| SyncError::io(dir, e))?;
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if skip_names.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            continue;
        }
        names.push(name);
    }
    names.sort();
    Ok(names)
}

/// Remove listed entries inside `dir` safely without ever following symlinks into their targets.
pub fn remove_dir_entries_safely(dir: &Path, names: &[String]) -> Result<(), SyncError> {
    for name in names {
        let path = dir.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(SyncError::io(&path, e)),
        };
        if meta.file_type().is_symlink() || meta.is_file() {
            fs::remove_file(&path).map_err(|e| SyncError::io(&path, e))?;
        } else if meta.is_dir() {
            fs::remove_dir_all(&path).map_err(|e| SyncError::io(&path, e))?;
        } else {
            fs::remove_file(&path).map_err(|e| SyncError::io(&path, e))?;
        }
    }
    Ok(())
}

/// Effective MCP configuration file path for a harness/scope (accounting for Claude's `~/.claude.json`).
pub fn effective_mcp_path(paths: &HarnessPaths) -> &Path {
    if paths.harness == Harness::Claude && (paths.is_global || paths.scope_label == "local") {
        paths.claude_json.as_deref().unwrap_or(&paths.mcp_file)
    } else {
        &paths.mcp_file
    }
}

/// Inspect everything `--clean` will remove in one `(src_paths -> dst_paths)` scope.
#[allow(clippy::too_many_arguments)]
pub fn inspect_scope_clean_plan(
    src_paths: &HarnessPaths,
    dst_paths: &HarnessPaths,
    dst_adapter: &dyn HarnessAdapter,
    categories: &[Category],
    include_synced_skills: bool,
    also_cli_skills: bool,
    include_builtin_plugins: bool,
) -> Result<ScopeCleanPlan, SyncError> {
    let mut plan = ScopeCleanPlan {
        scope: dst_paths.scope_label.clone(),
        target_root: dst_paths.root_dir.clone(),
        ..Default::default()
    };

    if categories.contains(&Category::Skills) {
        if is_same_path(&src_paths.skills_dir, &dst_paths.skills_dir) {
            plan.skills_shared_skip = Some(format!(
                "Skipped removing shared skills directory {} (same path as source harness)",
                dst_paths.skills_dir.display()
            ));
        } else {
            let skip_names: &[&str] =
                if dst_paths.harness == Harness::Claude && !include_synced_skills {
                    &["synced"]
                } else {
                    &[]
                };
            plan.skills_dir = Some(dst_paths.skills_dir.clone());
            plan.skills = list_cleanable_dir_entries(&dst_paths.skills_dir, skip_names)?;

            if dst_paths.harness == Harness::Agy && dst_paths.is_global && also_cli_skills {
                if let Some(ref cli_dir) = dst_paths.cli_skills_dir {
                    if !is_same_path(&src_paths.skills_dir, cli_dir) {
                        plan.cli_skills_dir = Some(cli_dir.clone());
                        plan.cli_skills = list_cleanable_dir_entries(cli_dir, &[])?;
                    }
                }
            }
        }
    }

    if categories.contains(&Category::Agents) {
        if is_same_path(&src_paths.agents_dir, &dst_paths.agents_dir) {
            plan.agents_shared_skip = Some(format!(
                "Skipped removing shared agents directory {} (same path as source harness)",
                dst_paths.agents_dir.display()
            ));
        } else {
            plan.agents_dir = Some(dst_paths.agents_dir.clone());
            plan.agents = list_cleanable_dir_entries(&dst_paths.agents_dir, &[])?;
        }
    }

    if categories.contains(&Category::Mcp) {
        let (eff_file, servers, shared_note) = dst_adapter.list_cleanable_mcp_servers(dst_paths)?;
        if is_same_path(effective_mcp_path(src_paths), &eff_file) {
            plan.mcp_shared_skip = Some(format!(
                "Skipped clearing shared MCP config file {} (same path as source harness)",
                eff_file.display()
            ));
        } else {
            plan.mcp_file = Some(eff_file);
            plan.mcp_servers = servers;
            plan.mcp_shared_file_note = shared_note;
        }
    }

    if categories.contains(&Category::Plugins) {
        if is_same_path(&src_paths.plugins_dir, &dst_paths.plugins_dir) {
            plan.plugins_shared_skip = Some(format!(
                "Skipped removing shared plugins directory {} (same path as source harness)",
                dst_paths.plugins_dir.display()
            ));
        } else {
            let (eff_dir, plugins, note) =
                dst_adapter.list_cleanable_plugins(dst_paths, include_builtin_plugins)?;
            plan.plugins_dir = Some(eff_dir);
            plan.plugins = plugins;
            plan.plugins_shared_file_note = note;
        }
    }

    if categories.contains(&Category::Instructions) {
        let shared_with_source =
            is_same_path(&src_paths.instructions_file, &dst_paths.instructions_file)
                || src_paths
                    .instructions_read_candidates
                    .iter()
                    .any(|cand| cand.exists() && is_same_path(cand, &dst_paths.instructions_file));
        if shared_with_source {
            plan.instructions_shared_skip = Some(format!(
                "Skipped removing shared instructions file {} (same path as source harness)",
                dst_paths.instructions_file.display()
            ));
        } else {
            plan.instructions_file = Some(dst_paths.instructions_file.clone());
            if fs::symlink_metadata(&dst_paths.instructions_file).is_ok() {
                let fname = dst_paths
                    .instructions_file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("AGENTS.md")
                    .to_string();
                plan.instructions = vec![fname];
            }
        }
    }

    Ok(plan)
}

/// Execute (or dry-run preview) a previously inspected `ScopeCleanPlan`.
pub fn execute_scope_clean(
    plan: &ScopeCleanPlan,
    dst_paths: &HarnessPaths,
    dst_adapter: &dyn HarnessAdapter,
    manifest: &mut SyncManifest,
    include_builtin_plugins: bool,
    dry_run: bool,
) -> Result<ScopeCleanReport, SyncError> {
    let mut report = ScopeCleanReport {
        dry_run,
        ..Default::default()
    };

    if let Some(ref w) = plan.skills_shared_skip {
        report.warnings.push(w.clone());
    }
    if let Some(ref w) = plan.agents_shared_skip {
        report.warnings.push(w.clone());
    }
    if let Some(ref w) = plan.mcp_shared_skip {
        report.warnings.push(w.clone());
    }
    if let Some(ref w) = plan.plugins_shared_skip {
        report.warnings.push(w.clone());
    }
    if let Some(ref w) = plan.instructions_shared_skip {
        report.warnings.push(w.clone());
    }

    if plan.skills_shared_skip.is_none() {
        if let Some(ref dir) = plan.skills_dir {
            if !dry_run {
                remove_dir_entries_safely(dir, &plan.skills)?;
                if let Some(ref cli_dir) = plan.cli_skills_dir {
                    remove_dir_entries_safely(cli_dir, &plan.cli_skills)?;
                }
                manifest.skills.clear();
            }
            report.removed_skills = plan.skills.clone();
            report.removed_cli_skills = plan.cli_skills.clone();
        }
    }

    if plan.agents_shared_skip.is_none() {
        if let Some(ref dir) = plan.agents_dir {
            if !dry_run {
                remove_dir_entries_safely(dir, &plan.agents)?;
                manifest.agents.clear();
            }
            report.removed_agents = plan.agents.clone();
        }
    }

    if plan.mcp_shared_skip.is_none() && plan.mcp_file.is_some() {
        let removed = dst_adapter.clear_all_mcp_servers(dst_paths, dry_run)?;
        if !dry_run {
            manifest.mcp_servers.clear();
        }
        report.removed_mcp_servers = removed;
    }

    if plan.plugins_shared_skip.is_none() && plan.plugins_dir.is_some() {
        let removed = dst_adapter.clear_all_plugins(dst_paths, include_builtin_plugins, dry_run)?;
        if !dry_run {
            manifest.plugins.clear();
        }
        report.removed_plugins = removed;
    }

    if plan.instructions_shared_skip.is_none() {
        if let Some(ref file_path) = plan.instructions_file {
            if !dry_run {
                if let Ok(meta) = fs::symlink_metadata(file_path) {
                    if meta.file_type().is_symlink() || meta.is_file() {
                        fs::remove_file(file_path).map_err(|e| SyncError::io(file_path, e))?;
                    }
                }
                manifest.instructions.clear();
            }
            report.removed_instructions = plan.instructions.clone();
        }
    }

    Ok(report)
}
