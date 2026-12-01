use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use serde_yaml::Mapping;
use walkdir::WalkDir;

use crate::adapters::plugins::{
    check_plugin_compatibility, extract_manifest_metadata, infer_is_lsp_plugin,
    load_plugin_contents_from_dir, stage_opencode_plugin, summarize_plugin_dir,
    PluginCompatibility, ReadPluginsResult,
};
use crate::adapters::{
    apply_agent_files_sync, apply_json_mcp_map_merge, discover_legacy_commands_as_skills,
    discover_standard_skill_dirs, list_cleanable_dir_entries, read_json_object_or_empty,
    remove_dir_entries_safely, render_standard_skill_md, sse_bridge_stdio_args,
    validate_agent_name, write_sorted_json_object, AdapterReadOptions, AdapterWriteOptions,
    HarnessAdapter, ReadAgentsResult, ReadMcpResult, ReadSkillsResult,
};
use crate::error::SyncError;
use crate::frontmatter::{get_str, get_val, insert_str, parse_markdown, serialize_markdown};
use crate::fs_utils::{
    atomic_write, copy_dir_recursive_with_override, hash_bytes, hash_directory_with_override,
    is_same_path,
};
use crate::jsonc::parse_jsonc_file;
use crate::model::{
    canonical_env_to_opencode, expand_canonical_mcp_env, opencode_env_to_canonical, AgentMode,
    CanonicalAgent, CanonicalMcpServer, CanonicalMcpTransport, CanonicalOAuth, CanonicalPlugin,
    CanonicalSkill, CanonicalTool, CategoryReport, ExecutionPolicy, Harness, ItemAction,
    ItemOutcome, ModelTier, OpenCodeSchema,
};
use crate::paths::HarnessPaths;
use crate::state::{ManagedPlugin, SyncManifest};
use crate::status::{DiagnosticIssue, DiagnosticSeverity};

pub struct OpenCodeAdapter;

impl HarnessAdapter for OpenCodeAdapter {
    fn harness(&self) -> Harness {
        Harness::Opencode
    }

    fn read_skills(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadSkillsResult, SyncError> {
        let mut res = ReadSkillsResult::default();
        discover_standard_skill_dirs(&paths.skills_dir, &[], &mut res.skills, &mut res.warnings)?;
        if opts.include_commands {
            if let Some(ref cmds_dir) = paths.commands_dir {
                discover_legacy_commands_as_skills(cmds_dir, &mut res.skills, &mut res.warnings)?;
            }
        }
        Ok(res)
    }

    fn render_skill_md(
        &self,
        skill: &CanonicalSkill,
        opts: &AdapterWriteOptions,
    ) -> Result<(Vec<u8>, Vec<String>), SyncError> {
        render_standard_skill_md(skill, opts.raw_skills, false, false)
    }

    fn read_agents(&self, paths: &HarnessPaths) -> Result<ReadAgentsResult, SyncError> {
        let mut res = ReadAgentsResult::default();

        // 1. Standalone Markdown agents under `agents/**/*.md`
        if paths.agents_dir.is_dir() {
            let mut md_files: Vec<PathBuf> = WalkDir::new(&paths.agents_dir)
                .follow_links(true)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .map(|e| e.into_path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
                .collect();
            md_files.sort();

            for file_path in md_files {
                let Ok(rel) = file_path.strip_prefix(&paths.agents_dir) else {
                    continue;
                };
                let derived_id = rel
                    .with_extension("")
                    .components()
                    .filter_map(|c| c.as_os_str().to_str())
                    .collect::<Vec<_>>()
                    .join("-");
                if derived_id.is_empty() || derived_id.starts_with('.') {
                    continue;
                }

                let raw =
                    fs::read_to_string(&file_path).map_err(|e| SyncError::io(&file_path, e))?;
                let parsed = match parse_markdown(&raw) {
                    Ok(p) => p,
                    Err(e) => {
                        res.warnings.push(format!(
                            "Skipped OpenCode agent {}: invalid YAML ({e})",
                            file_path.display()
                        ));
                        continue;
                    }
                };
                let fm = parsed.frontmatter.unwrap_or_default();
                let name = get_str(&fm, "name")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&derived_id)
                    .to_string();
                if let Some(reason) = validate_agent_name(&name) {
                    res.warnings
                        .push(format!("Skipped OpenCode agent '{name}': {reason}"));
                    continue;
                }
                let description = get_str(&fm, "description")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("OpenCode custom agent")
                    .to_string();
                let mode = match get_str(&fm, "mode").map(str::trim) {
                    Some("subagent") => AgentMode::Subagent,
                    Some("primary") => AgentMode::Primary,
                    _ => AgentMode::All,
                };
                let raw_model = get_str(&fm, "model").map(|s| s.trim().to_string());
                let model_tier = raw_model.as_deref().map(parse_opencode_model_tier);
                let policy = infer_policy_from_opencode_fm(&fm);

                res.agents.insert(
                    name.clone(),
                    CanonicalAgent {
                        name,
                        description,
                        body: parsed.body,
                        model_tier,
                        raw_model,
                        reasoning_effort: None,
                        policy,
                        mode,
                        tools: Vec::new(),
                        disallowed_tools: Vec::new(),
                        skills: Vec::new(),
                        inline_mcp_servers: BTreeMap::new(),
                        source_warnings: Vec::new(),
                    },
                );
            }
        }

        // 2. Inline agents in `opencode.json(c)` under `"agents"` (V2) or `"agent"` (V1)
        if paths.mcp_file.is_file() {
            if let Ok(Value::Object(root)) = parse_jsonc_file(&paths.mcp_file) {
                for key in ["agents", "agent"] {
                    if let Some(agents_map) = root.get(key).and_then(|v| v.as_object()) {
                        for (name, val) in agents_map {
                            // Skip built-in override-only entries without a system prompt/description
                            let Some(obj) = val.as_object() else {
                                continue;
                            };
                            if obj.get("disabled").and_then(|v| v.as_bool()) == Some(true)
                                || obj.get("disable").and_then(|v| v.as_bool()) == Some(true)
                            {
                                continue;
                            }
                            let body = obj
                                .get("system")
                                .or_else(|| obj.get("prompt"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let Some(desc) = obj
                                .get("description")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.trim().is_empty())
                            else {
                                continue;
                            };
                            if res.agents.contains_key(name) || validate_agent_name(name).is_some()
                            {
                                continue;
                            }
                            let mode = match obj.get("mode").and_then(|v| v.as_str()) {
                                Some("subagent") => AgentMode::Subagent,
                                Some("primary") => AgentMode::Primary,
                                _ => AgentMode::All,
                            };
                            let raw_model = obj
                                .get("model")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());
                            let model_tier = raw_model.as_deref().map(parse_opencode_model_tier);
                            res.agents.insert(
                                name.clone(),
                                CanonicalAgent {
                                    name: name.clone(),
                                    description: desc.to_string(),
                                    body,
                                    model_tier,
                                    raw_model,
                                    reasoning_effort: None,
                                    policy: None,
                                    mode,
                                    tools: Vec::new(),
                                    disallowed_tools: Vec::new(),
                                    skills: Vec::new(),
                                    inline_mcp_servers: BTreeMap::new(),
                                    source_warnings: Vec::new(),
                                },
                            );
                        }
                    }
                }
            }
        }

        Ok(res)
    }

    fn write_agents(
        &self,
        agents: &BTreeMap<String, CanonicalAgent>,
        paths: &HarnessPaths,
        manifest: &mut SyncManifest,
        opts: &AdapterWriteOptions,
    ) -> Result<CategoryReport, SyncError> {
        apply_agent_files_sync(
            agents,
            &paths.agents_dir,
            "md",
            false,
            manifest,
            opts,
            |agent| render_opencode_agent_md(agent, opts.opencode_schema),
        )
    }

    fn read_mcp(
        &self,
        paths: &HarnessPaths,
        _opts: &AdapterReadOptions,
    ) -> Result<ReadMcpResult, SyncError> {
        let mut res = ReadMcpResult::default();
        if !paths.mcp_file.is_file() {
            return Ok(res);
        }
        let val = parse_jsonc_file(&paths.mcp_file)?;
        let Some(mcp_obj) = val.get("mcp").and_then(|v| v.as_object()) else {
            return Ok(res);
        };

        // Read V1 legacy entries directly under `mcp.<name>` first
        for (k, v) in mcp_obj {
            if k == "servers" || k == "timeout" {
                continue;
            }
            if v.is_object() {
                match parse_opencode_mcp_entry(k, v) {
                    Ok(srv) => {
                        res.servers.insert(k.clone(), srv);
                    }
                    Err(reason) => res.warnings.push(reason),
                }
            }
        }

        // Read V2 native entries under `mcp.servers.<name>` (V2 takes precedence per OpenCode docs!)
        if let Some(servers) = mcp_obj.get("servers").and_then(|v| v.as_object()) {
            for (k, v) in servers {
                match parse_opencode_mcp_entry(k, v) {
                    Ok(srv) => {
                        res.servers.insert(k.clone(), srv);
                    }
                    Err(reason) => res.warnings.push(reason),
                }
            }
        }

        Ok(res)
    }

    fn write_mcp(
        &self,
        servers: &BTreeMap<String, CanonicalMcpServer>,
        paths: &HarnessPaths,
        manifest: &mut SyncManifest,
        opts: &AdapterWriteOptions,
    ) -> Result<CategoryReport, SyncError> {
        let mut root = read_opencode_json_or_empty(&paths.mcp_file)?;
        if !root.contains_key("$schema") {
            root.insert(
                "$schema".to_string(),
                Value::String("https://opencode.ai/config.json".to_string()),
            );
        }

        let schema = match opts.opencode_schema {
            OpenCodeSchema::V1 => OpenCodeSchema::V1,
            OpenCodeSchema::V2 | OpenCodeSchema::Auto => OpenCodeSchema::V2,
        };

        let mut mcp_obj = match root.remove("mcp") {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };

        let (report, dirty) = match schema {
            OpenCodeSchema::V2 | OpenCodeSchema::Auto => {
                let existing_val = mcp_obj
                    .remove("servers")
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let mut target_servers: BTreeMap<String, Value> = match existing_val {
                    Value::Object(m) => m.into_iter().collect(),
                    _ => BTreeMap::new(),
                };
                let (rep, dirty) = apply_json_mcp_map_merge(
                    servers,
                    &mut target_servers,
                    &paths.mcp_file,
                    manifest,
                    opts,
                    |srv| Ok(render_opencode_mcp_entry(srv, opts, OpenCodeSchema::V2)),
                )?;
                let servers_map: Map<String, Value> = target_servers.into_iter().collect();
                mcp_obj.insert("servers".to_string(), Value::Object(servers_map));
                (rep, dirty)
            }
            OpenCodeSchema::V1 => {
                // Separate non-server V2 keys (`servers`, `timeout`) if present
                let preserved_servers = mcp_obj.remove("servers");
                let preserved_timeout = mcp_obj.remove("timeout");
                let mut target_servers: BTreeMap<String, Value> = mcp_obj.into_iter().collect();
                let (rep, dirty) = apply_json_mcp_map_merge(
                    servers,
                    &mut target_servers,
                    &paths.mcp_file,
                    manifest,
                    opts,
                    |srv| Ok(render_opencode_mcp_entry(srv, opts, OpenCodeSchema::V1)),
                )?;
                mcp_obj = target_servers.into_iter().collect();
                if let Some(s) = preserved_servers {
                    mcp_obj.insert("servers".to_string(), s);
                }
                if let Some(t) = preserved_timeout {
                    mcp_obj.insert("timeout".to_string(), t);
                }
                (rep, dirty)
            }
        };

        if dirty && !opts.dry_run {
            let sorted_mcp: Map<String, Value> = mcp_obj
                .into_iter()
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect();
            root.insert("mcp".to_string(), Value::Object(sorted_mcp));
            write_sorted_json_object(&paths.mcp_file, root)?;
        }

        Ok(report)
    }

    fn list_target_agent_names(&self, paths: &HarnessPaths) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        let Ok(rd) = fs::read_dir(&paths.agents_dir) else {
            return set;
        };
        for entry in rd.filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() && p.extension().is_some_and(|e| e == "md") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    set.insert(stem.to_string());
                }
            }
        }
        set
    }

    fn preview_agent_target(
        &self,
        agent: &CanonicalAgent,
        paths: &HarnessPaths,
        opts: &AdapterWriteOptions,
    ) -> Result<(PathBuf, Vec<u8>), SyncError> {
        let (bytes, _) = render_opencode_agent_md(agent, opts.opencode_schema)?;
        Ok((paths.agents_dir.join(format!("{}.md", agent.name)), bytes))
    }

    fn read_target_mcp_hashes(
        &self,
        paths: &HarnessPaths,
    ) -> Result<BTreeMap<String, String>, SyncError> {
        let mut out = BTreeMap::new();
        if !paths.mcp_file.is_file() {
            return Ok(out);
        }
        let val = parse_jsonc_file(&paths.mcp_file)?;
        if let Some(mcp_obj) = val.get("mcp").and_then(|v| v.as_object()) {
            for (k, v) in mcp_obj {
                if k == "servers" || k == "timeout" {
                    continue;
                }
                if v.is_object() {
                    out.insert(k.clone(), hash_bytes(&serde_json::to_vec(v)?));
                }
            }
            if let Some(servers) = mcp_obj.get("servers").and_then(|v| v.as_object()) {
                for (k, v) in servers {
                    out.insert(k.clone(), hash_bytes(&serde_json::to_vec(v)?));
                }
            }
        }
        Ok(out)
    }

    fn preview_mcp_hash(
        &self,
        server: &CanonicalMcpServer,
        opts: &AdapterWriteOptions,
    ) -> Result<Option<String>, SyncError> {
        let schema = match opts.opencode_schema {
            OpenCodeSchema::V1 => OpenCodeSchema::V1,
            OpenCodeSchema::V2 | OpenCodeSchema::Auto => OpenCodeSchema::V2,
        };
        match render_opencode_mcp_entry(server, opts, schema) {
            Ok((val, _)) => Ok(Some(hash_bytes(&serde_json::to_vec(&val)?))),
            Err(_) => Ok(None),
        }
    }

    fn doctor_validate(
        &self,
        paths: &HarnessPaths,
        _opts: &AdapterReadOptions,
        issues: &mut Vec<DiagnosticIssue>,
    ) -> Result<(), SyncError> {
        let scope = paths.scope_label.clone();
        if paths.mcp_file.is_file() {
            if let Err(e) = parse_jsonc_file(&paths.mcp_file) {
                issues.push(DiagnosticIssue {
                    scope,
                    category: "mcp".to_string(),
                    severity: DiagnosticSeverity::Error,
                    path: Some(paths.mcp_file.clone()),
                    message: e.to_string(),
                });
            }
        }
        Ok(())
    }

    fn list_cleanable_mcp_servers(
        &self,
        paths: &HarnessPaths,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError> {
        let mut names = BTreeSet::new();
        if paths.mcp_file.is_file() {
            let root = read_opencode_json_or_empty(&paths.mcp_file)?;
            if let Some(mcp_obj) = root.get("mcp").and_then(|v| v.as_object()) {
                for (k, v) in mcp_obj {
                    if k != "servers" && k != "timeout" && v.is_object() {
                        names.insert(k.clone());
                    }
                }
                if let Some(servers) = mcp_obj.get("servers").and_then(|v| v.as_object()) {
                    for k in servers.keys() {
                        names.insert(k.clone());
                    }
                }
            }
        }
        Ok((
            paths.mcp_file.clone(),
            names.into_iter().collect(),
            Some(
                "Clears only MCP server entries under \"mcp\" (preserves $schema, model, provider, and other OpenCode settings)"
                    .to_string(),
            ),
        ))
    }

    fn clear_all_mcp_servers(
        &self,
        paths: &HarnessPaths,
        dry_run: bool,
    ) -> Result<Vec<String>, SyncError> {
        if !paths.mcp_file.is_file() {
            return Ok(Vec::new());
        }
        let mut root = read_opencode_json_or_empty(&paths.mcp_file)?;
        let mut removed = BTreeSet::new();
        let mut v1_keys = Vec::new();
        if let Some(mcp_obj) = root.get("mcp").and_then(|v| v.as_object()) {
            for (k, v) in mcp_obj {
                if k != "servers" && k != "timeout" && v.is_object() {
                    removed.insert(k.clone());
                    v1_keys.push(k.clone());
                }
            }
            if let Some(servers) = mcp_obj.get("servers").and_then(|v| v.as_object()) {
                for k in servers.keys() {
                    removed.insert(k.clone());
                }
            }
        }
        let removed_vec: Vec<String> = removed.into_iter().collect();
        if !dry_run && !removed_vec.is_empty() {
            if let Some(mcp_obj) = root.get_mut("mcp").and_then(|v| v.as_object_mut()) {
                mcp_obj.remove("servers");
                for k in v1_keys {
                    mcp_obj.remove(&k);
                }
            }
            write_sorted_json_object(&paths.mcp_file, root)?;
        }
        Ok(removed_vec)
    }

    fn read_plugins(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadPluginsResult, SyncError> {
        let mut res = ReadPluginsResult::default();
        if !paths.plugins_dir.is_dir() {
            return Ok(res);
        }

        for entry_name in list_cleanable_dir_entries(&paths.plugins_dir, &[])? {
            let p = paths.plugins_dir.join(&entry_name);
            let Ok(meta) = fs::metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                let mpath = p.join("plugin.json");
                if !mpath.is_file() {
                    continue;
                }
                let manifest_obj = read_json_object_or_empty(&mpath).ok();
                let (name, version, description, author, homepage, repository, license, keywords) =
                    extract_manifest_metadata(manifest_obj.as_ref(), &entry_name, "1.0.0");
                let contents = load_plugin_contents_from_dir(
                    &p,
                    manifest_obj.as_ref(),
                    opts.include_commands,
                )?;
                res.warnings.extend(contents.warnings.clone());
                let is_lsp_plugin =
                    infer_is_lsp_plugin(&name, description.as_deref(), &p, &contents);
                res.plugins.insert(
                    name.clone(),
                    CanonicalPlugin {
                        name,
                        marketplace: None,
                        version,
                        description,
                        author,
                        homepage,
                        repository,
                        license,
                        keywords,
                        enabled: true,
                        source_dir: p,
                        skills: contents.skills,
                        agents: contents.agents,
                        mcp_servers: contents.mcp_servers,
                        hooks_file: contents.hooks_file,
                        rules_files: contents.rules_files,
                        opencode_plugin_files: contents.opencode_plugin_files,
                        pi_extension_files: contents.pi_extension_files,
                        lsp_servers: contents.lsp_servers,
                        is_lsp_plugin,
                        source_warnings: Vec::new(),
                    },
                );
            } else if meta.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e == "js" || e == "ts" || e == "mjs")
            {
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&entry_name)
                    .to_string();
                res.plugins.insert(
                    stem.clone(),
                    CanonicalPlugin {
                        name: stem,
                        marketplace: None,
                        version: "1.0.0".to_string(),
                        description: None,
                        author: None,
                        homepage: None,
                        repository: None,
                        license: None,
                        keywords: Vec::new(),
                        enabled: true,
                        source_dir: paths.plugins_dir.clone(),
                        skills: BTreeMap::new(),
                        agents: BTreeMap::new(),
                        mcp_servers: BTreeMap::new(),
                        hooks_file: None,
                        rules_files: Vec::new(),
                        opencode_plugin_files: vec![p],
                        pi_extension_files: Vec::new(),
                        lsp_servers: Vec::new(),
                        is_lsp_plugin: false,
                        source_warnings: Vec::new(),
                    },
                );
            }
        }

        Ok(res)
    }

    fn write_plugins(
        &self,
        plugins: &BTreeMap<String, CanonicalPlugin>,
        src_paths: &HarnessPaths,
        dst_paths: &HarnessPaths,
        manifest: &mut SyncManifest,
        opts: &AdapterWriteOptions,
    ) -> Result<CategoryReport, SyncError> {
        if is_same_path(&src_paths.plugins_dir, &dst_paths.plugins_dir) {
            return Ok(CategoryReport::default());
        }

        let mut report = CategoryReport::default();
        let mut active_names = HashSet::new();

        for (name, plugin) in plugins {
            if let PluginCompatibility::Incompatible { reason } =
                check_plugin_compatibility(plugin, Harness::Opencode)
            {
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::SkippedUnsupported,
                    detail: Some(reason),
                });
                continue;
            }

            active_names.insert(name.clone());
            let staged = stage_and_hash_opencode_plugin(plugin, dst_paths, opts)?;
            report.warnings.extend(staged.stage_warnings);

            let is_managed = manifest.plugins.contains_key(name);
            let confirmed = opts.confirmed_overwrites.plugins.contains(name);

            let summary = format!(
                "v{}, {} skill(s), {} JS/TS module(s)",
                plugin.version,
                plugin.skills.len(),
                staged.native_files.len()
            );

            if !staged.any_exists {
                if !opts.dry_run {
                    if staged.has_bundle {
                        let target_dir = dst_paths.plugins_dir.join(&plugin.name);
                        let mut copy_warns = Vec::new();
                        copy_dir_recursive_with_override(
                            staged.stage_tmp.path(),
                            &target_dir,
                            None,
                            &mut copy_warns,
                        )?;
                        report.warnings.extend(copy_warns);
                    }
                    for (fname, bytes) in &staged.native_files {
                        atomic_write(&dst_paths.plugins_dir.join(fname), bytes)?;
                    }
                    manifest.plugins.insert(
                        name.clone(),
                        ManagedPlugin {
                            hash: staged.desired_hash,
                            version: Some(plugin.version.clone()),
                            registry_key: None,
                            entries: staged.desired_entries,
                        },
                    );
                }
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::Created,
                    detail: Some(summary),
                });
            } else if staged.existing_matches {
                if !opts.dry_run && is_managed {
                    manifest.plugins.insert(
                        name.clone(),
                        ManagedPlugin {
                            hash: staged.desired_hash,
                            version: Some(plugin.version.clone()),
                            registry_key: None,
                            entries: staged.desired_entries,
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
                    if staged.has_bundle {
                        let target_dir = dst_paths.plugins_dir.join(&plugin.name);
                        if target_dir.exists() {
                            remove_dir_entries_safely(
                                &dst_paths.plugins_dir,
                                std::slice::from_ref(&plugin.name),
                            )?;
                        }
                        let mut copy_warns = Vec::new();
                        copy_dir_recursive_with_override(
                            staged.stage_tmp.path(),
                            &target_dir,
                            None,
                            &mut copy_warns,
                        )?;
                        report.warnings.extend(copy_warns);
                    }
                    for (fname, bytes) in &staged.native_files {
                        atomic_write(&dst_paths.plugins_dir.join(fname), bytes)?;
                    }
                    manifest.plugins.insert(
                        name.clone(),
                        ManagedPlugin {
                            hash: staged.desired_hash,
                            version: Some(plugin.version.clone()),
                            registry_key: None,
                            entries: staged.desired_entries,
                        },
                    );
                }
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::Updated,
                    detail: Some(if !is_managed && opts.force {
                        format!("adopted existing plugin via --force ({summary})")
                    } else if confirmed && (!is_managed || opts.require_explicit_overwrite_confirm)
                    {
                        format!("overwrote existing plugin (user confirmed: {summary})")
                    } else {
                        summary
                    }),
                });
            } else {
                let msg = format!(
                    "Plugin '{name}' already exists in {} and was not confirmed for overwrite; confirm overwrite or pass --force",
                    dst_paths.plugins_dir.display()
                );
                report.warnings.push(msg.clone());
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::SkippedConflict,
                    detail: Some(msg),
                });
            }
        }

        if opts.prune && !opts.assume_empty_target {
            let to_prune: Vec<(String, ManagedPlugin)> = manifest
                .plugins
                .iter()
                .filter(|(k, _)| !active_names.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (name, managed) in to_prune {
                if !opts.dry_run {
                    let entries = if managed.entries.is_empty() {
                        vec![name.clone()]
                    } else {
                        managed.entries.clone()
                    };
                    remove_dir_entries_safely(&dst_paths.plugins_dir, &entries)?;
                    manifest.plugins.remove(&name);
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

    fn list_target_plugin_names(&self, paths: &HarnessPaths) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        for name in list_cleanable_dir_entries(&paths.plugins_dir, &[]).unwrap_or_default() {
            let p = paths.plugins_dir.join(&name);
            if p.is_dir() && p.join("plugin.json").is_file() {
                set.insert(name);
            } else if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e == "js" || e == "ts" || e == "mjs")
            {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    set.insert(stem.to_string());
                }
            }
        }
        set
    }

    fn list_cleanable_plugins(
        &self,
        paths: &HarnessPaths,
        _include_builtin: bool,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError> {
        let names = list_cleanable_dir_entries(&paths.plugins_dir, &[])?;
        Ok((paths.plugins_dir.clone(), names, None))
    }

    fn clear_all_plugins(
        &self,
        paths: &HarnessPaths,
        _include_builtin: bool,
        dry_run: bool,
    ) -> Result<Vec<String>, SyncError> {
        let names = list_cleanable_dir_entries(&paths.plugins_dir, &[])?;
        if !dry_run && !names.is_empty() {
            remove_dir_entries_safely(&paths.plugins_dir, &names)?;
        }
        Ok(names)
    }

    fn inspect_target_plugin(
        &self,
        plugin: &CanonicalPlugin,
        dst_paths: &HarnessPaths,
        opts: &AdapterWriteOptions,
    ) -> Result<Option<(PathBuf, bool, String)>, SyncError> {
        let staged = stage_and_hash_opencode_plugin(plugin, dst_paths, opts)?;
        if !staged.any_exists {
            return Ok(None);
        }
        let target_path = if staged.has_bundle && dst_paths.plugins_dir.join(&plugin.name).exists()
        {
            dst_paths.plugins_dir.join(&plugin.name)
        } else if let Some(first) = staged.desired_entries.first() {
            dst_paths.plugins_dir.join(first)
        } else {
            dst_paths.plugins_dir.clone()
        };
        let summary = if target_path.is_dir() {
            summarize_plugin_dir(&target_path)
        } else {
            format!("{} JS/TS plugin file(s)", staged.native_files.len())
        };
        Ok(Some((target_path, staged.existing_matches, summary)))
    }
}

struct StagedOpenCodePlugin {
    stage_tmp: tempfile::TempDir,
    has_bundle: bool,
    stage_warnings: Vec<String>,
    native_files: Vec<(String, Vec<u8>)>,
    desired_entries: Vec<String>,
    desired_hash: String,
    any_exists: bool,
    existing_matches: bool,
}

fn stage_and_hash_opencode_plugin(
    plugin: &CanonicalPlugin,
    dst_paths: &HarnessPaths,
    opts: &AdapterWriteOptions,
) -> Result<StagedOpenCodePlugin, SyncError> {
    let stage_tmp = tempfile::TempDir::new().map_err(|e| SyncError::io("<tempdir>", e))?;
    let (has_bundle, stage_warnings) = stage_opencode_plugin(plugin, stage_tmp.path(), opts)?;

    let mut hash_input = Vec::new();
    let mut desired_entries: Vec<String> = Vec::new();
    if has_bundle {
        let b_hash = hash_directory_with_override(stage_tmp.path(), None)?;
        hash_input.extend_from_slice(b_hash.as_bytes());
        desired_entries.push(plugin.name.clone());
    }
    let mut native_files: Vec<(String, Vec<u8>)> = Vec::new();
    for src_file in &plugin.opencode_plugin_files {
        if let Some(fname) = src_file.file_name().and_then(|n| n.to_str()) {
            let bytes = fs::read(src_file).map_err(|e| SyncError::io(src_file, e))?;
            hash_input.extend_from_slice(fname.as_bytes());
            hash_input.extend_from_slice(&bytes);
            desired_entries.push(fname.to_string());
            native_files.push((fname.to_string(), bytes));
        }
    }
    let desired_hash = hash_bytes(&hash_input);

    let any_exists = !opts.assume_empty_target
        && desired_entries
            .iter()
            .any(|e| dst_paths.plugins_dir.join(e).exists());
    let all_exist = !opts.assume_empty_target
        && !desired_entries.is_empty()
        && desired_entries
            .iter()
            .all(|e| dst_paths.plugins_dir.join(e).exists());

    let existing_matches = if all_exist {
        let mut ex_input = Vec::new();
        let mut ok = true;
        if has_bundle {
            let bdir = dst_paths.plugins_dir.join(&plugin.name);
            if bdir.is_dir() {
                if let Ok(h) = hash_directory_with_override(&bdir, None) {
                    ex_input.extend_from_slice(h.as_bytes());
                } else {
                    ok = false;
                }
            } else {
                ok = false;
            }
        }
        for (fname, _) in &native_files {
            let fp = dst_paths.plugins_dir.join(fname);
            if let Ok(b) = fs::read(&fp) {
                ex_input.extend_from_slice(fname.as_bytes());
                ex_input.extend_from_slice(&b);
            } else {
                ok = false;
            }
        }
        ok && hash_bytes(&ex_input) == desired_hash
    } else {
        false
    };

    Ok(StagedOpenCodePlugin {
        stage_tmp,
        has_bundle,
        stage_warnings,
        native_files,
        desired_entries,
        desired_hash,
        any_exists,
        existing_matches,
    })
}

fn read_opencode_json_or_empty(path: &Path) -> Result<Map<String, Value>, SyncError> {
    if !path.is_file() {
        return Ok(Map::new());
    }
    let val = parse_jsonc_file(path)?;
    match val {
        Value::Object(m) => Ok(m),
        _ => Err(SyncError::InvalidArgument(format!(
            "OpenCode config {} root must be a JSON object",
            path.display()
        ))),
    }
}

fn parse_opencode_model_tier(model: &str) -> ModelTier {
    let lower = model.to_ascii_lowercase();
    if lower.contains("haiku")
        || lower.contains("flash")
        || lower.contains("luna")
        || lower.contains("mini")
    {
        ModelTier::Fast
    } else if lower.contains("sonnet") {
        ModelTier::Balanced
    } else if lower.contains("opus") || lower.contains("pro") || lower.contains("sol") {
        ModelTier::Pro
    } else {
        ModelTier::Inherit
    }
}

fn infer_policy_from_opencode_fm(fm: &Mapping) -> Option<ExecutionPolicy> {
    // V2: `permissions: [{ action: edit, resource: "*", effect: deny }, ...]`
    if let Some(perms) = get_val(fm, "permissions").and_then(|v| v.as_sequence()) {
        let mut denies_edit = false;
        let mut denies_shell = false;
        for rule in perms {
            if let Some(m) = rule.as_mapping() {
                let action = get_str(m, "action").unwrap_or("");
                let effect = get_str(m, "effect").unwrap_or("");
                if effect == "deny" {
                    if action == "edit" || action == "*" {
                        denies_edit = true;
                    }
                    if action == "shell" || action == "*" {
                        denies_shell = true;
                    }
                }
            }
        }
        if denies_edit && denies_shell {
            return Some(ExecutionPolicy::ReadOnly);
        }
    }
    // V1: `permission: { edit: deny, bash: deny }`
    if let Some(perm_map) = get_val(fm, "permission").and_then(|v| v.as_mapping()) {
        let edit_deny = get_str(perm_map, "edit") == Some("deny");
        let bash_deny = get_str(perm_map, "bash") == Some("deny");
        if edit_deny && bash_deny {
            return Some(ExecutionPolicy::ReadOnly);
        }
    }
    None
}

pub fn render_opencode_agent_md(
    agent: &CanonicalAgent,
    schema: OpenCodeSchema,
) -> Result<(Vec<u8>, Vec<String>), SyncError> {
    let warnings = agent.source_warnings.clone();
    let mut fm = Mapping::new();
    insert_str(&mut fm, "description", &agent.description);

    let mode_str = match agent.mode {
        AgentMode::Subagent => "subagent",
        AgentMode::Primary => "primary",
        AgentMode::All => "all",
    };
    insert_str(&mut fm, "mode", mode_str);

    // Preserve explicit `provider/model` identifiers (OpenCode requires `provider/model` format)
    if let Some(ref raw_m) = agent.raw_model {
        if raw_m.contains('/') {
            insert_str(&mut fm, "model", raw_m);
        }
    }

    match schema {
        OpenCodeSchema::V2 | OpenCodeSchema::Auto => {
            let mut rules: Vec<serde_yaml::Value> = Vec::new();
            if agent.policy == Some(ExecutionPolicy::ReadOnly) {
                rules.push(v2_perm_rule("edit", "*", "deny"));
                rules.push(v2_perm_rule("shell", "*", "deny"));
            } else if agent.policy == Some(ExecutionPolicy::FullAccess) {
                rules.push(v2_perm_rule("edit", "*", "allow"));
                rules.push(v2_perm_rule("shell", "*", "allow"));
            }
            for dt in &agent.disallowed_tools {
                if let Some(act) = canonical_tool_to_opencode_action(dt) {
                    rules.push(v2_perm_rule(act, "*", "deny"));
                }
            }
            if !rules.is_empty() {
                fm.insert(
                    serde_yaml::Value::String("permissions".to_string()),
                    serde_yaml::Value::Sequence(rules),
                );
            }
        }
        OpenCodeSchema::V1 => {
            let mut perm_map = Mapping::new();
            if agent.policy == Some(ExecutionPolicy::ReadOnly) {
                insert_str(&mut perm_map, "edit", "deny");
                insert_str(&mut perm_map, "bash", "deny");
            } else if agent.policy == Some(ExecutionPolicy::FullAccess) {
                insert_str(&mut perm_map, "edit", "allow");
                insert_str(&mut perm_map, "bash", "allow");
            }
            if !perm_map.is_empty() {
                fm.insert(
                    serde_yaml::Value::String("permission".to_string()),
                    serde_yaml::Value::Mapping(perm_map),
                );
            }
        }
    }

    let serialized = serialize_markdown(&fm, &agent.body)?;
    Ok((serialized.into_bytes(), warnings))
}

fn v2_perm_rule(action: &str, resource: &str, effect: &str) -> serde_yaml::Value {
    let mut m = Mapping::new();
    insert_str(&mut m, "action", action);
    insert_str(&mut m, "resource", resource);
    insert_str(&mut m, "effect", effect);
    serde_yaml::Value::Mapping(m)
}

fn canonical_tool_to_opencode_action(tool: &CanonicalTool) -> Option<&'static str> {
    match tool {
        CanonicalTool::Edit | CanonicalTool::Write => Some("edit"),
        CanonicalTool::Shell => Some("shell"),
        CanonicalTool::Read => Some("read"),
        CanonicalTool::Search => Some("grep"),
        CanonicalTool::Glob => Some("glob"),
        CanonicalTool::WebFetch => Some("webfetch"),
        CanonicalTool::WebSearch => Some("websearch"),
        CanonicalTool::Subagent => Some("subagent"),
        _ => None,
    }
}

/// Parse an OpenCode MCP server entry (supports BOTH V2 and V1 field names seamlessly!).
pub fn parse_opencode_mcp_entry(name: &str, entry: &Value) -> Result<CanonicalMcpServer, String> {
    let Some(obj) = entry.as_object() else {
        return Err(format!("OpenCode MCP server '{name}' is not a JSON object"));
    };

    let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let transport = match kind {
        "local" => {
            let Some(cmd_arr) = obj.get("command").and_then(|v| v.as_array()) else {
                return Err(format!(
                    "OpenCode local MCP server '{name}' missing 'command' array"
                ));
            };
            let parts: Vec<String> = cmd_arr
                .iter()
                .filter_map(|v| v.as_str().map(opencode_env_to_canonical))
                .collect();
            let Some((first, rest)) = parts.split_first() else {
                return Err(format!(
                    "OpenCode local MCP server '{name}' has empty 'command' array"
                ));
            };
            let env = obj
                .get("environment")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| {
                            v.as_str()
                                .map(|s| (k.clone(), opencode_env_to_canonical(s)))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let cwd = obj
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            CanonicalMcpTransport::Stdio {
                command: first.clone(),
                args: rest.to_vec(),
                env,
                cwd,
            }
        }
        "remote" => {
            let Some(url) = obj.get("url").and_then(|v| v.as_str()) else {
                return Err(format!("OpenCode remote MCP server '{name}' missing 'url'"));
            };
            let headers = obj
                .get("headers")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| {
                            v.as_str()
                                .map(|s| (k.clone(), opencode_env_to_canonical(s)))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let (oauth, oauth_disabled) = match obj.get("oauth") {
                Some(Value::Bool(false)) => (None, true),
                Some(Value::Object(oa)) => (
                    Some(CanonicalOAuth {
                        client_id: oa
                            .get("client_id")
                            .or_else(|| oa.get("clientId"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        client_secret: oa
                            .get("client_secret")
                            .or_else(|| oa.get("clientSecret"))
                            .and_then(|v| v.as_str())
                            .map(opencode_env_to_canonical),
                        callback_port: oa
                            .get("callback_port")
                            .and_then(|v| v.as_u64())
                            .and_then(|n| u16::try_from(n).ok()),
                        callback_url: oa
                            .get("redirect_uri")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                    }),
                    false,
                ),
                _ => (None, false),
            };
            CanonicalMcpTransport::StreamableHttp {
                url: opencode_env_to_canonical(url),
                headers,
                oauth,
                oauth_disabled,
            }
        }
        other => {
            return Err(format!(
                "OpenCode MCP server '{name}' has unsupported type '{other}'"
            ));
        }
    };

    // Timeout: V2 `{ execution: ms }` OR V1 integer `ms`
    let timeout_ms = match obj.get("timeout") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::Object(tmap)) => tmap
            .get("execution")
            .or_else(|| tmap.get("startup"))
            .or_else(|| tmap.get("catalog"))
            .and_then(|v| v.as_i64()),
        _ => None,
    };
    let timeout_seconds = timeout_ms.and_then(|ms| {
        if ms > 0 {
            Some(((ms + 999) / 1000).max(1))
        } else {
            None
        }
    });

    // Disabled: V2 `disabled: true` OR V1 `enabled: false`
    let disabled = if let Some(d) = obj.get("disabled").and_then(|v| v.as_bool()) {
        d
    } else if let Some(en) = obj.get("enabled").and_then(|v| v.as_bool()) {
        !en
    } else {
        false
    };

    Ok(CanonicalMcpServer {
        name: name.to_string(),
        transport,
        timeout_seconds,
        disabled,
        enabled_tools: Vec::new(),
        disabled_tools: Vec::new(),
        description: None,
        source_warnings: Vec::new(),
    })
}

/// Render a `CanonicalMcpServer` to OpenCode V2 (`>= 2.0.0`) or V1 (`1.x`) JSON format.
pub fn render_opencode_mcp_entry(
    server: &CanonicalMcpServer,
    opts: &AdapterWriteOptions,
    schema: OpenCodeSchema,
) -> Result<(Value, Vec<String>), String> {
    let mut warnings = Vec::new();
    let effective = if opts.expand_env {
        let (expanded, unset) = expand_canonical_mcp_env(server, &|k| std::env::var(k).ok());
        if !unset.is_empty() {
            warnings.push(format!(
                "MCP server '{}': unset env variable(s) kept literal: {}",
                server.name,
                unset.join(", ")
            ));
        }
        expanded
    } else {
        server.clone()
    };

    let mut had_env_default = false;
    let mut to_oc_env = |s: &str| -> String {
        let (converted, had_def) = canonical_env_to_opencode(s);
        if had_def {
            had_env_default = true;
        }
        converted
    };

    let mut out = BTreeMap::<String, Value>::new();
    match &effective.transport {
        CanonicalMcpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            out.insert("type".to_string(), Value::String("local".to_string()));
            let mut cmd_vec = Vec::with_capacity(1 + args.len());
            cmd_vec.push(Value::String(to_oc_env(command)));
            for a in args {
                cmd_vec.push(Value::String(to_oc_env(a)));
            }
            out.insert("command".to_string(), Value::Array(cmd_vec));

            if !env.is_empty() {
                let m: Map<String, Value> = env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(to_oc_env(v))))
                    .collect();
                out.insert("environment".to_string(), Value::Object(m));
            }
            if let Some(c) = cwd {
                out.insert("cwd".to_string(), Value::String(c.clone()));
            }
        }
        CanonicalMcpTransport::StreamableHttp {
            url,
            headers,
            oauth,
            oauth_disabled,
        } => {
            out.insert("type".to_string(), Value::String("remote".to_string()));
            out.insert("url".to_string(), Value::String(to_oc_env(url)));
            if !headers.is_empty() {
                let m: Map<String, Value> = headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(to_oc_env(v))))
                    .collect();
                out.insert("headers".to_string(), Value::Object(m));
            }
            if *oauth_disabled {
                out.insert("oauth".to_string(), Value::Bool(false));
            } else if let Some(oa) = oauth {
                let mut om = Map::new();
                let (id_k, sec_k) = match schema {
                    OpenCodeSchema::V1 => ("clientId", "clientSecret"),
                    OpenCodeSchema::V2 | OpenCodeSchema::Auto => ("client_id", "client_secret"),
                };
                if let Some(ref cid) = oa.client_id {
                    om.insert(id_k.to_string(), Value::String(cid.clone()));
                }
                if let Some(ref csec) = oa.client_secret {
                    om.insert(sec_k.to_string(), Value::String(to_oc_env(csec)));
                }
                if let Some(port) = oa.callback_port {
                    if schema != OpenCodeSchema::V1 {
                        om.insert("callback_port".to_string(), Value::Number(port.into()));
                    }
                }
                if !om.is_empty() {
                    out.insert("oauth".to_string(), Value::Object(om));
                }
            }
        }
        CanonicalMcpTransport::Sse { url, headers } => {
            if !opts.bridge_sse {
                return Err(format!(
                    "MCP server '{}' uses legacy 'sse' transport which OpenCode V2 does not support natively (re-run with --bridge-sse to wrap via `npx -y mcp-remote`)",
                    server.name
                ));
            }
            out.insert("type".to_string(), Value::String("local".to_string()));
            let mut cmd_vec = vec![Value::String("npx".to_string())];
            for a in sse_bridge_stdio_args(url, headers) {
                cmd_vec.push(Value::String(to_oc_env(&a)));
            }
            out.insert("command".to_string(), Value::Array(cmd_vec));
            warnings.push(format!(
                "MCP server '{}': bridged legacy 'sse' server via `npx -y mcp-remote`",
                server.name
            ));
        }
        CanonicalMcpTransport::Ws { .. } => {
            return Err(format!(
                "MCP server '{}' uses WebSocket ('ws') transport which is not supported in OpenCode",
                server.name
            ));
        }
    }

    if had_env_default {
        warnings.push(format!(
            "MCP server '{}': OpenCode {{env:VAR}} syntax does not support ':-default' fallbacks; converted to {{env:VAR}} (or pass --expand-env)",
            server.name
        ));
    }

    if let Some(secs) = effective.timeout_seconds {
        if secs > 0 {
            let ms = secs * 1000;
            match schema {
                OpenCodeSchema::V1 => {
                    out.insert("timeout".to_string(), Value::Number(ms.into()));
                }
                OpenCodeSchema::V2 | OpenCodeSchema::Auto => {
                    let mut tm = Map::new();
                    tm.insert("execution".to_string(), Value::Number(ms.into()));
                    out.insert("timeout".to_string(), Value::Object(tm));
                }
            }
        }
    }

    if effective.disabled {
        match schema {
            OpenCodeSchema::V1 => {
                out.insert("enabled".to_string(), Value::Bool(false));
            }
            OpenCodeSchema::V2 | OpenCodeSchema::Auto => {
                out.insert("disabled".to_string(), Value::Bool(true));
            }
        }
    }

    let map: Map<String, Value> = out.into_iter().collect();
    Ok((Value::Object(map), warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn opencode_v2_and_v1_mcp_rendering_and_parsing() {
        let srv = CanonicalMcpServer {
            name: "docs".to_string(),
            transport: CanonicalMcpTransport::Stdio {
                command: "npx".to_string(),
                args: vec!["-y".to_string(), "docs-mcp".to_string()],
                env: BTreeMap::from([("API_KEY".to_string(), "${DOCS_KEY}".to_string())]),
                cwd: Some(".".to_string()),
            },
            timeout_seconds: Some(60),
            disabled: true,
            enabled_tools: vec![],
            disabled_tools: vec![],
            description: None,
            source_warnings: vec![],
        };

        // V2 schema
        let (v2, _) =
            render_opencode_mcp_entry(&srv, &AdapterWriteOptions::default(), OpenCodeSchema::V2)
                .unwrap();
        assert_eq!(v2["type"], "local");
        assert_eq!(v2["command"], json!(["npx", "-y", "docs-mcp"]));
        assert_eq!(v2["environment"]["API_KEY"], "{env:DOCS_KEY}");
        assert_eq!(v2["disabled"], true);
        assert_eq!(v2["timeout"]["execution"], 60000);

        // V1 schema
        let (v1, _) =
            render_opencode_mcp_entry(&srv, &AdapterWriteOptions::default(), OpenCodeSchema::V1)
                .unwrap();
        assert_eq!(v1["enabled"], false);
        assert_eq!(v1["timeout"], 60000);
        assert!(v1.get("disabled").is_none());

        // Reader parses BOTH V2 and V1 identically back to canonical
        let p2 = parse_opencode_mcp_entry("docs", &v2).unwrap();
        let p1 = parse_opencode_mcp_entry("docs", &v1).unwrap();
        assert_eq!(p2, p1);
        assert_eq!(p2.timeout_seconds, Some(60));
        assert!(p2.disabled);
        match p2.transport {
            CanonicalMcpTransport::Stdio {
                command, args, env, ..
            } => {
                assert_eq!(command, "npx");
                assert_eq!(args, vec!["-y", "docs-mcp"]);
                assert_eq!(env.get("API_KEY").map(String::as_str), Some("${DOCS_KEY}"));
            }
            _ => panic!("expected stdio"),
        }
    }

    #[test]
    fn opencode_v2_agent_renders_permissions_list() {
        let agent = CanonicalAgent {
            name: "reviewer".to_string(),
            description: "Read-only reviewer".to_string(),
            body: "Review diffs.\n".to_string(),
            model_tier: Some(ModelTier::Pro),
            raw_model: Some("anthropic/claude-sonnet-5-5".to_string()),
            reasoning_effort: None,
            policy: Some(ExecutionPolicy::ReadOnly),
            mode: AgentMode::Subagent,
            tools: vec![],
            disallowed_tools: vec![],
            skills: vec![],
            inline_mcp_servers: BTreeMap::new(),
            source_warnings: vec![],
        };

        let (bytes, _) = render_opencode_agent_md(&agent, OpenCodeSchema::V2).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let parsed = parse_markdown(&text).unwrap();
        let fm = parsed.frontmatter.unwrap();
        assert_eq!(get_str(&fm, "mode"), Some("subagent"));
        assert_eq!(get_str(&fm, "model"), Some("anthropic/claude-sonnet-5-5"));
        assert_eq!(
            infer_policy_from_opencode_fm(&fm),
            Some(ExecutionPolicy::ReadOnly)
        );
    }

    #[test]
    fn opencode_clear_all_mcp_servers_wipes_v1_and_v2_while_preserving_settings() {
        let tmp = tempfile::TempDir::new().unwrap();
        let oc_dir = tmp.path().join(".config/opencode");
        fs::create_dir_all(&oc_dir).unwrap();
        let cfg = oc_dir.join("opencode.jsonc");
        fs::write(
            &cfg,
            r#"{
  // OpenCode config
  "$schema": "https://opencode.ai/config.json",
  "model": "anthropic/claude-sonnet-5-5",
  "provider": { "anthropic": {} },
  "mcp": {
    "timeout": { "execution": 30000 },
    "v1_legacy": { "type": "local", "command": ["echo", "hi"] },
    "servers": {
      "v2_remote": { "type": "remote", "url": "https://example.com/mcp" }
    }
  }
}
"#,
        )
        .unwrap();

        let paths = HarnessPaths {
            harness: Harness::Opencode,
            scope_label: "global".to_string(),
            is_global: true,
            root_dir: oc_dir.clone(),
            skills_dir: oc_dir.join("skills"),
            extra_read_skills_dirs: vec![],
            commands_dir: None,
            agents_dir: oc_dir.join("agents"),
            mcp_file: cfg.clone(),
            plugins_dir: oc_dir.join("plugins"),
            plugin_registry_file: None,
            plugin_config_file: Some(cfg.clone()),
            claude_json: None,
            local_project_key: None,
            settings_files: vec![],
            cli_skills_dir: None,
            shared_gemini_skills_dir: None,
            workspace_root: None,
            instructions_file: oc_dir.join("AGENTS.md"),
            instructions_read_candidates: vec![oc_dir.join("AGENTS.md")],
            plugin_marketplaces_dir: None,
        };

        let adapter = OpenCodeAdapter;
        let (_file, listed, note) = adapter.list_cleanable_mcp_servers(&paths).unwrap();
        assert_eq!(listed, vec!["v1_legacy", "v2_remote"]);
        assert!(note.unwrap().contains("$schema"));

        let removed = adapter.clear_all_mcp_servers(&paths, false).unwrap();
        assert_eq!(removed, vec!["v1_legacy", "v2_remote"]);

        let after: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(after["$schema"], "https://opencode.ai/config.json");
        assert_eq!(after["model"], "anthropic/claude-sonnet-5-5");
        assert!(after["provider"].is_object());
        assert_eq!(after["mcp"]["timeout"]["execution"], 30000);
        assert!(after["mcp"].get("v1_legacy").is_none());
        assert!(after["mcp"].get("servers").is_none());
    }
}
