use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue};

use crate::adapters::plugins::{
    apply_dir_plugins_sync, extract_manifest_metadata, infer_is_lsp_plugin,
    inspect_dir_plugin_target, load_plugin_contents_from_dir, stage_codex_plugin,
    summarize_plugin_dir, ReadPluginsResult,
};
use crate::adapters::{
    apply_agent_files_sync, discover_standard_skill_dirs, list_cleanable_dir_entries,
    read_json_object_or_empty, remove_dir_entries_safely, render_standard_skill_md,
    sse_bridge_stdio_args, validate_agent_name, AdapterReadOptions, AdapterWriteOptions,
    HarnessAdapter, ReadAgentsResult, ReadMcpResult, ReadSkillsResult,
};
use crate::error::SyncError;
use crate::fs_utils::{atomic_write, hash_bytes, is_same_path};
use crate::model::{
    expand_canonical_mcp_env, extract_bearer_env_ref, extract_pure_env_ref, AgentMode,
    CanonicalAgent, CanonicalMcpServer, CanonicalMcpTransport, CanonicalOAuth, CanonicalPlugin,
    CanonicalSkill, CategoryReport, Harness, ItemAction, ItemOutcome, ModelTier,
};
use crate::paths::HarnessPaths;
use crate::state::{ManagedMcp, SyncManifest};
use crate::status::{DiagnosticIssue, DiagnosticSeverity};

pub struct CodexAdapter;

impl HarnessAdapter for CodexAdapter {
    fn harness(&self) -> Harness {
        Harness::Codex
    }

    fn read_skills(
        &self,
        paths: &HarnessPaths,
        _opts: &AdapterReadOptions,
    ) -> Result<ReadSkillsResult, SyncError> {
        let mut res = ReadSkillsResult::default();
        discover_standard_skill_dirs(&paths.skills_dir, &[], &mut res.skills, &mut res.warnings)?;
        // Also discover legacy `~/.codex/skills/` (skipping `.system` bundled skills)
        for extra in &paths.extra_read_skills_dirs {
            discover_standard_skill_dirs(extra, &[".system"], &mut res.skills, &mut res.warnings)?;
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
        if !paths.agents_dir.is_dir() {
            return Ok(res);
        }

        let mut files: Vec<PathBuf> = fs::read_dir(&paths.agents_dir)
            .map_err(|e| SyncError::io(&paths.agents_dir, e))?
            .filter_map(|e| e.ok().map(|de| de.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        files.sort();

        for file_path in files {
            let raw = fs::read_to_string(&file_path).map_err(|e| SyncError::io(&file_path, e))?;
            let doc = match raw.parse::<DocumentMut>() {
                Ok(d) => d,
                Err(e) => {
                    res.warnings.push(format!(
                        "Skipped Codex agent {}: invalid TOML ({e})",
                        file_path.display()
                    ));
                    continue;
                }
            };
            let Some(name) = doc.get("name").and_then(|v| v.as_str()).map(str::trim) else {
                res.warnings.push(format!(
                    "Skipped Codex agent {}: missing required 'name'",
                    file_path.display()
                ));
                continue;
            };
            if let Some(reason) = validate_agent_name(name) {
                res.warnings.push(format!(
                    "Skipped Codex agent '{name}' in {}: {reason}",
                    file_path.display()
                ));
                continue;
            }
            let Some(description) = doc
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                res.warnings.push(format!(
                    "Skipped Codex agent '{name}' in {}: missing required 'description'",
                    file_path.display()
                ));
                continue;
            };
            let Some(instructions) = doc.get("developer_instructions").and_then(|v| v.as_str())
            else {
                res.warnings.push(format!(
                    "Skipped Codex agent '{name}' in {}: missing required 'developer_instructions'",
                    file_path.display()
                ));
                continue;
            };

            let raw_model = doc
                .get("model")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string());
            let model_tier = raw_model.as_deref().map(parse_codex_model_tier);
            let reasoning_effort = doc
                .get("model_reasoning_effort")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string());

            res.agents.insert(
                name.to_string(),
                CanonicalAgent {
                    name: name.to_string(),
                    description: description.to_string(),
                    body: instructions.to_string(),
                    model_tier,
                    raw_model,
                    reasoning_effort,
                    policy: None,
                    mode: AgentMode::Subagent,
                    tools: Vec::new(),
                    disallowed_tools: Vec::new(),
                    skills: Vec::new(),
                    inline_mcp_servers: BTreeMap::new(),
                    source_warnings: Vec::new(),
                },
            );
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
            "toml",
            false,
            manifest,
            opts,
            render_codex_agent_toml,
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
        let raw =
            fs::read_to_string(&paths.mcp_file).map_err(|e| SyncError::io(&paths.mcp_file, e))?;
        let doc = raw
            .parse::<DocumentMut>()
            .map_err(|e| SyncError::toml_parse(&paths.mcp_file, e))?;

        let Some(mcp_table) = doc.get("mcp_servers").and_then(|v| v.as_table()) else {
            return Ok(res);
        };

        for (name, item) in mcp_table.iter() {
            let Some(tbl) = item.as_table_like() else {
                continue;
            };
            match parse_codex_mcp_table(name, tbl) {
                Ok(srv) => {
                    res.servers.insert(name.to_string(), srv);
                }
                Err(reason) => res.warnings.push(reason),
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
        let mut report = CategoryReport::default();

        // Load existing config.toml losslessly (preserving all comments, [projects.*], [plugins.*], etc.)
        let mut doc = if paths.mcp_file.is_file() {
            let raw = fs::read_to_string(&paths.mcp_file)
                .map_err(|e| SyncError::io(&paths.mcp_file, e))?;
            raw.parse::<DocumentMut>()
                .map_err(|e| SyncError::toml_parse(&paths.mcp_file, e))?
        } else {
            DocumentMut::new()
        };

        let mut converted_names = HashSet::new();
        let mut dirty = false;

        for (name, srv) in servers {
            report.warnings.extend(srv.source_warnings.clone());
            match build_codex_mcp_table(srv, opts) {
                Err(skip_reason) => {
                    report.warnings.push(skip_reason.clone());
                    report.items.push(ItemOutcome {
                        name: name.clone(),
                        action: ItemAction::SkippedUnsupported,
                        detail: Some(skip_reason),
                    });
                }
                Ok((new_table, warnings)) => {
                    report.warnings.extend(warnings);
                    converted_names.insert(name.clone());

                    let desired_hash = hash_toml_table(&new_table);
                    let is_managed = manifest.mcp_servers.contains_key(name);

                    let existing_hash = if opts.assume_empty_target {
                        None
                    } else {
                        doc.get("mcp_servers")
                            .and_then(|v| v.as_table())
                            .and_then(|t| t.get(name))
                            .and_then(|v| v.as_table_like())
                            .map(hash_toml_table_like)
                    };

                    match existing_hash {
                        None => {
                            let mcp_tbl = ensure_mcp_servers_table(&mut doc);
                            mcp_tbl.insert(name, Item::Table(new_table));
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
                        Some(ex_hash) => {
                            let confirmed = opts.confirmed_overwrites.mcp.contains(name);
                            if ex_hash == desired_hash {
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
                                let mcp_tbl = ensure_mcp_servers_table(&mut doc);
                                mcp_tbl.insert(name, Item::Table(new_table));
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
                                    paths.mcp_file.display()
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
                if let Some(mcp_tbl) = doc.get_mut("mcp_servers").and_then(|v| v.as_table_mut()) {
                    if mcp_tbl.remove(&name).is_some() {
                        dirty = true;
                    }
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

        if dirty && !opts.dry_run {
            let mut rendered = doc.to_string();
            if !rendered.ends_with('\n') {
                rendered.push('\n');
            }
            atomic_write(&paths.mcp_file, rendered.as_bytes())?;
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
            if p.is_file() && p.extension().is_some_and(|e| e == "toml") {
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
        _opts: &AdapterWriteOptions,
    ) -> Result<(PathBuf, Vec<u8>), SyncError> {
        let (bytes, _) = render_codex_agent_toml(agent)?;
        Ok((paths.agents_dir.join(format!("{}.toml", agent.name)), bytes))
    }

    fn read_target_mcp_hashes(
        &self,
        paths: &HarnessPaths,
    ) -> Result<BTreeMap<String, String>, SyncError> {
        let mut out = BTreeMap::new();
        if !paths.mcp_file.is_file() {
            return Ok(out);
        }
        let raw =
            fs::read_to_string(&paths.mcp_file).map_err(|e| SyncError::io(&paths.mcp_file, e))?;
        let doc = raw
            .parse::<DocumentMut>()
            .map_err(|e| SyncError::toml_parse(&paths.mcp_file, e))?;
        if let Some(mcp_table) = doc.get("mcp_servers").and_then(|v| v.as_table()) {
            for (name, item) in mcp_table.iter() {
                if let Some(tbl) = item.as_table_like() {
                    out.insert(name.to_string(), hash_toml_table_like(tbl));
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
        match build_codex_mcp_table(server, opts) {
            Ok((tbl, _)) => Ok(Some(hash_toml_table(&tbl))),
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

        // Validate config.toml
        if paths.mcp_file.is_file() {
            match fs::read_to_string(&paths.mcp_file)
                .map_err(|e| SyncError::io(&paths.mcp_file, e))
                .and_then(|raw| {
                    raw.parse::<DocumentMut>()
                        .map_err(|e| SyncError::toml_parse(&paths.mcp_file, e))
                }) {
                Ok(_) => {}
                Err(e) => issues.push(DiagnosticIssue {
                    scope: scope.clone(),
                    category: "mcp".to_string(),
                    severity: DiagnosticSeverity::Error,
                    path: Some(paths.mcp_file.clone()),
                    message: e.to_string(),
                }),
            }
        }

        // Validate .codex/agents/*.toml
        if paths.agents_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&paths.agents_dir) {
                for entry in rd.filter_map(|e| e.ok()) {
                    let p = entry.path();
                    if p.is_file() && p.extension().is_some_and(|e| e == "toml") {
                        match fs::read_to_string(&p)
                            .map_err(|e| SyncError::io(&p, e))
                            .and_then(|raw| {
                                raw.parse::<DocumentMut>()
                                    .map_err(|e| SyncError::toml_parse(&p, e))
                            }) {
                            Err(e) => issues.push(DiagnosticIssue {
                                scope: scope.clone(),
                                category: "agents".to_string(),
                                severity: DiagnosticSeverity::Error,
                                path: Some(p),
                                message: e.to_string(),
                            }),
                            Ok(doc) => {
                                for req in ["name", "description", "developer_instructions"] {
                                    if doc.get(req).and_then(|v| v.as_str()).is_none() {
                                        issues.push(DiagnosticIssue {
                                            scope: scope.clone(),
                                            category: "agents".to_string(),
                                            severity: DiagnosticSeverity::Error,
                                            path: Some(p.clone()),
                                            message: format!(
                                                "Codex custom agent missing required '{req}' string field"
                                            ),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn list_cleanable_mcp_servers(
        &self,
        paths: &HarnessPaths,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError> {
        let mut names = Vec::new();
        if paths.mcp_file.is_file() {
            let raw = fs::read_to_string(&paths.mcp_file)
                .map_err(|e| SyncError::io(&paths.mcp_file, e))?;
            let doc = raw
                .parse::<DocumentMut>()
                .map_err(|e| SyncError::toml_parse(&paths.mcp_file, e))?;
            if let Some(mcp_table) = doc.get("mcp_servers").and_then(|v| v.as_table()) {
                for (name, _) in mcp_table.iter() {
                    names.push(name.to_string());
                }
            }
        }
        names.sort();
        Ok((
            paths.mcp_file.clone(),
            names,
            Some(
                "Clears only [mcp_servers] table in config.toml (preserves comments, model, [projects.*], [plugins.*])"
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
        let raw =
            fs::read_to_string(&paths.mcp_file).map_err(|e| SyncError::io(&paths.mcp_file, e))?;
        let mut doc = raw
            .parse::<DocumentMut>()
            .map_err(|e| SyncError::toml_parse(&paths.mcp_file, e))?;
        let mut removed: Vec<String> = doc
            .get("mcp_servers")
            .and_then(|v| v.as_table())
            .map(|t| t.iter().map(|(k, _)| k.to_string()).collect())
            .unwrap_or_default();
        removed.sort();
        if !dry_run && !removed.is_empty() {
            let mut now_empty = false;
            if let Some(mcp_tbl) = doc.get_mut("mcp_servers").and_then(|v| v.as_table_mut()) {
                for name in &removed {
                    mcp_tbl.remove(name);
                }
                now_empty = mcp_tbl.is_empty();
            }
            if now_empty {
                doc.remove("mcp_servers");
            }
            let mut rendered = doc.to_string();
            if !rendered.is_empty() && !rendered.ends_with('\n') {
                rendered.push('\n');
            }
            atomic_write(&paths.mcp_file, rendered.as_bytes())?;
        }
        Ok(removed)
    }

    fn read_plugins(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadPluginsResult, SyncError> {
        let mut res = ReadPluginsResult::default();
        let cfg_path = paths
            .plugin_config_file
            .as_deref()
            .unwrap_or(&paths.mcp_file);

        let mut seen_names: HashSet<String> = HashSet::new();

        // 1. Read `[plugins."<name>@<mp>"]` entries from `config.toml`
        if cfg_path.is_file() {
            let raw = fs::read_to_string(cfg_path).map_err(|e| SyncError::io(cfg_path, e))?;
            let doc = raw
                .parse::<DocumentMut>()
                .map_err(|e| SyncError::toml_parse(cfg_path, e))?;
            if let Some(plugins_tbl) = doc.get("plugins").and_then(|v| v.as_table()) {
                for (raw_key, item) in plugins_tbl.iter() {
                    let (plug_name, mp) = match raw_key.split_once('@') {
                        Some((n, m)) => (n.to_string(), Some(m.to_string())),
                        None => (raw_key.to_string(), None),
                    };
                    if !opts.include_builtin_plugins
                        && mp.as_deref().is_some_and(is_codex_builtin_marketplace)
                    {
                        continue;
                    }
                    let enabled = item
                        .as_table_like()
                        .and_then(|t| t.get("enabled"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    if !enabled && !opts.include_disabled_plugins {
                        res.warnings.push(format!(
                            "Skipped disabled Codex plugin '{raw_key}' (pass --include-disabled-plugins to include)"
                        ));
                        continue;
                    }

                    let Some((plug_dir, dir_version)) =
                        resolve_codex_plugin_dir(paths, &plug_name, mp.as_deref())
                    else {
                        res.warnings.push(format!(
                            "Skipped Codex plugin '{raw_key}': plugin cache directory not found under {}",
                            paths.plugins_dir.display()
                        ));
                        continue;
                    };

                    let manifest_path = [
                        plug_dir.join("plugin.json"),
                        plug_dir.join(".codex-plugin").join("plugin.json"),
                    ]
                    .into_iter()
                    .find(|p| p.is_file());
                    let manifest_obj = manifest_path
                        .as_deref()
                        .and_then(|p| read_json_object_or_empty(p).ok());
                    let (
                        name,
                        version,
                        description,
                        author,
                        homepage,
                        repository,
                        license,
                        keywords,
                    ) = extract_manifest_metadata(
                        manifest_obj.as_ref(),
                        &plug_name,
                        dir_version.as_deref().unwrap_or("1.0.0"),
                    );
                    let contents = load_plugin_contents_from_dir(
                        &plug_dir,
                        manifest_obj.as_ref(),
                        opts.include_commands,
                    )?;
                    res.warnings.extend(contents.warnings.clone());
                    let is_lsp_plugin =
                        infer_is_lsp_plugin(&name, description.as_deref(), &plug_dir, &contents);
                    seen_names.insert(name.clone());
                    res.plugins.insert(
                        name.clone(),
                        CanonicalPlugin {
                            name,
                            marketplace: mp,
                            version,
                            description,
                            author,
                            homepage,
                            repository,
                            license,
                            keywords,
                            enabled,
                            source_dir: plug_dir,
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
                }
            }
        }

        // 2. For project scope, also pick up direct bundles in `.codex/plugins/<name>/`
        if !paths.is_global && paths.plugins_dir.is_dir() {
            for dir_name in list_cleanable_dir_entries(&paths.plugins_dir, &[])? {
                if seen_names.contains(&dir_name) {
                    continue;
                }
                let plug_dir = paths.plugins_dir.join(&dir_name);
                if !fs::metadata(&plug_dir).is_ok_and(|m| m.is_dir()) {
                    continue;
                }
                let manifest_path = [
                    plug_dir.join("plugin.json"),
                    plug_dir.join(".codex-plugin").join("plugin.json"),
                ]
                .into_iter()
                .find(|p| p.is_file());
                let Some(mpath) = manifest_path else {
                    continue;
                };
                let manifest_obj = read_json_object_or_empty(&mpath).ok();
                let (name, version, description, author, homepage, repository, license, keywords) =
                    extract_manifest_metadata(manifest_obj.as_ref(), &dir_name, "1.0.0");
                let contents = load_plugin_contents_from_dir(
                    &plug_dir,
                    manifest_obj.as_ref(),
                    opts.include_commands,
                )?;
                res.warnings.extend(contents.warnings.clone());
                let is_lsp_plugin =
                    infer_is_lsp_plugin(&name, description.as_deref(), &plug_dir, &contents);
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
                        source_dir: plug_dir,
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
        let existing_names = self.list_target_plugin_names(dst_paths);
        let is_global = dst_paths.is_global;
        let plugins_dir = dst_paths.plugins_dir.clone();
        let cfg_path = dst_paths
            .plugin_config_file
            .clone()
            .unwrap_or_else(|| dst_paths.mcp_file.clone());

        apply_dir_plugins_sync(
            plugins,
            Harness::Codex,
            &existing_names,
            manifest,
            opts,
            |plugin| {
                let target_dir = if is_global {
                    plugins_dir
                        .join("harness-sync")
                        .join(&plugin.name)
                        .join(&plugin.version)
                } else {
                    plugins_dir.join(&plugin.name)
                };
                (target_dir, Some(format!("{}@harness-sync", plugin.name)))
            },
            |plugin, stage_dir| stage_codex_plugin(plugin, stage_dir, opts),
            |plugin, _target_dir| {
                set_codex_plugin_enabled(&cfg_path, &format!("{}@harness-sync", plugin.name), true)
            },
            |name, managed| {
                if is_global {
                    let parent = plugins_dir.join("harness-sync").join(name);
                    if parent.exists() {
                        fs::remove_dir_all(&parent).map_err(|e| SyncError::io(&parent, e))?;
                    }
                } else {
                    let p = plugins_dir.join(name);
                    if p.exists() {
                        remove_dir_entries_safely(&plugins_dir, &[name.to_string()])?;
                    }
                }
                let reg_key = managed
                    .registry_key
                    .clone()
                    .unwrap_or_else(|| format!("{name}@harness-sync"));
                remove_codex_plugin_entry(&cfg_path, &reg_key)
            },
        )
    }

    fn list_target_plugin_names(&self, paths: &HarnessPaths) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        let cfg_path = paths
            .plugin_config_file
            .as_deref()
            .unwrap_or(&paths.mcp_file);
        if cfg_path.is_file() {
            if let Ok(raw) = fs::read_to_string(cfg_path) {
                if let Ok(doc) = raw.parse::<DocumentMut>() {
                    if let Some(tbl) = doc.get("plugins").and_then(|v| v.as_table()) {
                        for (k, _) in tbl.iter() {
                            let (name, mp) = match k.split_once('@') {
                                Some((n, m)) => (n, Some(m)),
                                None => (k, None),
                            };
                            if !mp.is_some_and(is_codex_builtin_marketplace) {
                                set.insert(name.to_string());
                            }
                        }
                    }
                }
            }
        }
        if !paths.is_global {
            if let Ok(dirs) = list_cleanable_dir_entries(&paths.plugins_dir, &[]) {
                set.extend(dirs);
            }
        }
        set
    }

    fn list_cleanable_plugins(
        &self,
        paths: &HarnessPaths,
        include_builtin: bool,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError> {
        let mut names = BTreeSet::new();
        let cfg_path = paths
            .plugin_config_file
            .as_deref()
            .unwrap_or(&paths.mcp_file);
        if cfg_path.is_file() {
            let raw = fs::read_to_string(cfg_path).map_err(|e| SyncError::io(cfg_path, e))?;
            let doc = raw
                .parse::<DocumentMut>()
                .map_err(|e| SyncError::toml_parse(cfg_path, e))?;
            if let Some(tbl) = doc.get("plugins").and_then(|v| v.as_table()) {
                for (k, _) in tbl.iter() {
                    let mp = k.split_once('@').map(|(_, m)| m);
                    if !include_builtin && mp.is_some_and(is_codex_builtin_marketplace) {
                        continue;
                    }
                    names.insert(k.to_string());
                }
            }
        }
        if !paths.is_global && paths.plugins_dir.is_dir() {
            for dir_name in list_cleanable_dir_entries(&paths.plugins_dir, &[])? {
                names.insert(dir_name);
            }
        }
        Ok((
            paths.plugins_dir.clone(),
            names.into_iter().collect(),
            Some(
                "Removes non-builtin plugin entries from [plugins] in config.toml and their plugin dirs (preserves comments, model, [projects.*], [mcp_servers.*], and OpenAI built-in plugins)"
                    .to_string(),
            ),
        ))
    }

    fn clear_all_plugins(
        &self,
        paths: &HarnessPaths,
        include_builtin: bool,
        dry_run: bool,
    ) -> Result<Vec<String>, SyncError> {
        let (_dir, listed, _note) = self.list_cleanable_plugins(paths, include_builtin)?;
        if dry_run || listed.is_empty() {
            return Ok(listed);
        }

        let cfg_path = paths
            .plugin_config_file
            .as_deref()
            .unwrap_or(&paths.mcp_file);
        if cfg_path.is_file() {
            let raw = fs::read_to_string(cfg_path).map_err(|e| SyncError::io(cfg_path, e))?;
            let mut doc = raw
                .parse::<DocumentMut>()
                .map_err(|e| SyncError::toml_parse(cfg_path, e))?;
            let mut dirty = false;
            let mut now_empty = false;
            if let Some(tbl) = doc.get_mut("plugins").and_then(|v| v.as_table_mut()) {
                for key in &listed {
                    if tbl.remove(key).is_some() {
                        dirty = true;
                    }
                }
                now_empty = tbl.is_empty();
            }
            if now_empty {
                doc.remove("plugins");
            }
            if dirty {
                let mut rendered = doc.to_string();
                if !rendered.is_empty() && !rendered.ends_with('\n') {
                    rendered.push('\n');
                }
                atomic_write(cfg_path, rendered.as_bytes())?;
            }
        }

        for key in &listed {
            if paths.is_global {
                if let Some((plug_name, mp)) = key.split_once('@') {
                    let cache_entry = paths.plugins_dir.join(mp).join(plug_name);
                    if cache_entry.exists() {
                        fs::remove_dir_all(&cache_entry)
                            .map_err(|e| SyncError::io(&cache_entry, e))?;
                    }
                }
            } else {
                let plug_name = key.split_once('@').map_or(key.as_str(), |(n, _)| n);
                let p = paths.plugins_dir.join(plug_name);
                if p.exists() {
                    remove_dir_entries_safely(&paths.plugins_dir, &[plug_name.to_string()])?;
                }
            }
        }

        Ok(listed)
    }

    fn inspect_target_plugin(
        &self,
        plugin: &CanonicalPlugin,
        dst_paths: &HarnessPaths,
        opts: &AdapterWriteOptions,
    ) -> Result<Option<(PathBuf, bool, String)>, SyncError> {
        let primary_dir = if dst_paths.is_global {
            dst_paths
                .plugins_dir
                .join("harness-sync")
                .join(&plugin.name)
                .join(&plugin.version)
        } else {
            dst_paths.plugins_dir.join(&plugin.name)
        };

        let mut cross_source = None;
        let cfg_path = dst_paths
            .plugin_config_file
            .as_deref()
            .unwrap_or(&dst_paths.mcp_file);
        if cfg_path.is_file() {
            if let Ok(raw) = fs::read_to_string(cfg_path) {
                if let Ok(doc) = raw.parse::<DocumentMut>() {
                    if let Some(tbl) = doc.get("plugins").and_then(|v| v.as_table()) {
                        for (k, _) in tbl.iter() {
                            let (short, mp) = match k.split_once('@') {
                                Some((n, m)) => (n, Some(m)),
                                None => (k, None),
                            };
                            if short == plugin.name && !mp.is_some_and(is_codex_builtin_marketplace)
                            {
                                let summary_path = resolve_codex_plugin_dir(dst_paths, short, mp);
                                let (p, sum) = match summary_path {
                                    Some((dir, _)) => {
                                        let s = summarize_plugin_dir(&dir);
                                        (dir, format!("{k} ({s})"))
                                    }
                                    None => (
                                        cfg_path.to_path_buf(),
                                        format!("registered as {k} in config.toml"),
                                    ),
                                };
                                cross_source = Some((p, sum));
                                break;
                            }
                        }
                    }
                }
            }
        }

        inspect_dir_plugin_target(plugin, &primary_dir, cross_source, |p, stage| {
            stage_codex_plugin(p, stage, opts)
        })
    }
}

pub(crate) fn is_codex_builtin_marketplace(mp: &str) -> bool {
    matches!(mp, "openai-bundled" | "openai-primary-runtime")
}

fn resolve_codex_plugin_dir(
    paths: &HarnessPaths,
    plug_name: &str,
    marketplace: Option<&str>,
) -> Option<(PathBuf, Option<String>)> {
    if !paths.is_global {
        let direct = paths.plugins_dir.join(plug_name);
        if direct.is_dir() {
            return Some((direct, None));
        }
    }
    if let Some(mp) = marketplace {
        let parent = paths.plugins_dir.join(mp).join(plug_name);
        if parent.is_dir() {
            if let Ok(mut versions) = list_cleanable_dir_entries(&parent, &[]) {
                versions.sort();
                if let Some(ver) = versions.pop() {
                    let ver_dir = parent.join(&ver);
                    if ver_dir.is_dir() {
                        return Some((ver_dir, Some(ver)));
                    }
                }
            }
        }
    }
    None
}

fn set_codex_plugin_enabled(
    cfg_path: &Path,
    plugin_key: &str,
    enabled: bool,
) -> Result<(), SyncError> {
    let mut doc = if cfg_path.is_file() {
        let raw = fs::read_to_string(cfg_path).map_err(|e| SyncError::io(cfg_path, e))?;
        raw.parse::<DocumentMut>()
            .map_err(|e| SyncError::toml_parse(cfg_path, e))?
    } else {
        DocumentMut::new()
    };

    if !doc.contains_key("plugins") {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert("plugins", Item::Table(t));
    }
    if let Some(plugins_tbl) = doc.get_mut("plugins").and_then(|v| v.as_table_mut()) {
        let mut entry = Table::new();
        entry.insert("enabled", toml_edit::value(enabled));
        plugins_tbl.insert(plugin_key, Item::Table(entry));
    }

    let mut rendered = doc.to_string();
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    atomic_write(cfg_path, rendered.as_bytes())
}

fn remove_codex_plugin_entry(cfg_path: &Path, plugin_key: &str) -> Result<(), SyncError> {
    if !cfg_path.is_file() {
        return Ok(());
    }
    let raw = fs::read_to_string(cfg_path).map_err(|e| SyncError::io(cfg_path, e))?;
    let mut doc = raw
        .parse::<DocumentMut>()
        .map_err(|e| SyncError::toml_parse(cfg_path, e))?;
    let mut dirty = false;
    let mut now_empty = false;
    if let Some(tbl) = doc.get_mut("plugins").and_then(|v| v.as_table_mut()) {
        if tbl.remove(plugin_key).is_some() {
            dirty = true;
        }
        now_empty = tbl.is_empty();
    }
    if now_empty {
        doc.remove("plugins");
    }
    if dirty {
        let mut rendered = doc.to_string();
        if !rendered.is_empty() && !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        atomic_write(cfg_path, rendered.as_bytes())?;
    }
    Ok(())
}

fn ensure_mcp_servers_table(doc: &mut DocumentMut) -> &mut Table {
    if !doc.contains_key("mcp_servers") {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert("mcp_servers", Item::Table(t));
    }
    doc["mcp_servers"].as_table_mut().unwrap()
}

pub(crate) fn parse_codex_model_tier(model: &str) -> ModelTier {
    let lower = model.to_ascii_lowercase();
    if lower.contains("luna")
        || lower.contains("mini")
        || lower.contains("haiku")
        || lower.contains("flash")
    {
        ModelTier::Fast
    } else if lower.contains("sol")
        || lower.contains("astra")
        || lower.contains("pro")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("gpt-")
    {
        ModelTier::Pro
    } else {
        ModelTier::Inherit
    }
}

/// Render a `CanonicalAgent` as an official Codex standalone `.toml` custom agent file.
pub fn render_codex_agent_toml(
    agent: &CanonicalAgent,
) -> Result<(Vec<u8>, Vec<String>), SyncError> {
    let mut warnings = agent.source_warnings.clone();
    let mut doc = DocumentMut::new();

    doc.insert("name", toml_edit::value(agent.name.as_str()));
    doc.insert("description", toml_edit::value(agent.description.as_str()));

    if let Some(tier) = agent.model_tier {
        match tier {
            ModelTier::Fast => {
                doc.insert("model", toml_edit::value("gpt-6-luna"));
            }
            ModelTier::Balanced | ModelTier::Pro => {
                doc.insert("model", toml_edit::value("gpt-6.2-sol"));
            }
            ModelTier::Inherit => {}
        }
    }

    if let Some(ref effort) = agent.reasoning_effort {
        let lower = effort.to_ascii_lowercase();
        if ["low", "medium", "high", "xhigh", "max", "ultra"].contains(&lower.as_str()) {
            doc.insert("model_reasoning_effort", toml_edit::value(lower));
        }
    }

    if !agent.tools.is_empty() {
        warnings.push(format!(
            "Agent '{}': Codex custom agent TOML files inherit parent permissions and do not accept a per-agent 'tools' allowlist",
            agent.name
        ));
    }
    if !agent.inline_mcp_servers.is_empty() {
        warnings.push(format!(
            "Agent '{}': Codex custom agent TOML files inherit parent MCP servers from config.toml and ignore per-agent 'mcp_servers'",
            agent.name
        ));
    }

    let body = agent.body.trim_start_matches(['\r', '\n']);
    doc.insert("developer_instructions", toml_edit::value(body));

    let mut out = doc.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok((out.into_bytes(), warnings))
}

fn parse_codex_mcp_table(
    name: &str,
    tbl: &dyn toml_edit::TableLike,
) -> Result<CanonicalMcpServer, String> {
    let transport = if let Some(cmd) = tbl.get("command").and_then(|v| v.as_str()) {
        let args = tbl
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let env = tbl
            .get("env")
            .and_then(|v| v.as_table_like())
            .map(extract_toml_string_map)
            .unwrap_or_default();
        let cwd = tbl
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        CanonicalMcpTransport::Stdio {
            command: cmd.to_string(),
            args,
            env,
            cwd,
        }
    } else if let Some(url) = tbl.get("url").and_then(|v| v.as_str()) {
        let mut headers = tbl
            .get("http_headers")
            .and_then(|v| v.as_table_like())
            .map(extract_toml_string_map)
            .unwrap_or_default();

        // Reconstruct env_http_headers (`Header = "ENV_VAR"` -> `Header: "${ENV_VAR}"`)
        if let Some(env_hdrs) = tbl.get("env_http_headers").and_then(|v| v.as_table_like()) {
            for (hk, hv) in extract_toml_string_map(env_hdrs) {
                headers.insert(hk, format!("${{{hv}}}"));
            }
        }
        // Reconstruct bearer_token_env_var -> `Authorization: Bearer ${VAR}`
        if let Some(var_name) = tbl.get("bearer_token_env_var").and_then(|v| v.as_str()) {
            if !var_name.trim().is_empty() && !headers.contains_key("Authorization") {
                headers.insert(
                    "Authorization".to_string(),
                    format!("Bearer ${{{}}}", var_name.trim()),
                );
            }
        }

        let oauth = tbl
            .get("oauth")
            .and_then(|v| v.as_table_like())
            .map(|oa| CanonicalOAuth {
                client_id: oa
                    .get("client_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                client_secret: oa
                    .get("client_secret")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                callback_port: oa
                    .get("callback_port")
                    .and_then(|v| v.as_integer())
                    .and_then(|n| u16::try_from(n).ok()),
                callback_url: oa
                    .get("callback_url")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            });

        CanonicalMcpTransport::StreamableHttp {
            url: url.to_string(),
            headers,
            oauth,
            oauth_disabled: false,
        }
    } else {
        return Err(format!(
            "Codex MCP server '{name}' has neither 'command' nor 'url'"
        ));
    };

    let timeout_seconds = tbl.get("tool_timeout_sec").and_then(|v| {
        v.as_integer()
            .or_else(|| v.as_float().map(|f| f.ceil() as i64))
    });
    let disabled = tbl
        .get("enabled")
        .and_then(|v| v.as_bool())
        .map(|en| !en)
        .unwrap_or(false);
    let enabled_tools = tbl
        .get("enabled_tools")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let disabled_tools = tbl
        .get("disabled_tools")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    Ok(CanonicalMcpServer {
        name: name.to_string(),
        transport,
        timeout_seconds,
        disabled,
        enabled_tools,
        disabled_tools,
        description: None,
        source_warnings: Vec::new(),
    })
}

fn extract_toml_string_map(tbl: &dyn toml_edit::TableLike) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in tbl.iter() {
        if let Some(s) = v.as_str() {
            out.insert(k.to_string(), s.to_string());
        }
    }
    out
}

pub fn build_codex_mcp_table(
    server: &CanonicalMcpServer,
    opts: &AdapterWriteOptions,
) -> Result<(Table, Vec<String>), String> {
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

    let mut tbl = Table::new();
    match &effective.transport {
        CanonicalMcpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            tbl.insert("command", toml_edit::value(command.as_str()));
            if !args.is_empty() {
                let mut arr = Array::new();
                for a in args {
                    arr.push(a.as_str());
                }
                tbl.insert("args", Item::Value(TomlValue::Array(arr)));
            }
            if !env.is_empty() {
                let mut env_tbl = Table::new();
                for (k, v) in env {
                    env_tbl.insert(k, toml_edit::value(v.as_str()));
                }
                tbl.insert("env", Item::Table(env_tbl));
            }
            if let Some(c) = cwd {
                tbl.insert("cwd", toml_edit::value(c.as_str()));
            }
        }
        CanonicalMcpTransport::StreamableHttp {
            url,
            headers,
            oauth,
            ..
        } => {
            tbl.insert("url", toml_edit::value(url.as_str()));

            let mut static_headers = BTreeMap::new();
            let mut env_headers = BTreeMap::new();
            let mut bearer_env: Option<String> = None;

            for (hk, hv) in headers {
                if hk.eq_ignore_ascii_case("authorization") {
                    if let Some(var_name) = extract_bearer_env_ref(hv) {
                        bearer_env = Some(var_name.to_string());
                        continue;
                    }
                }
                if let Some(var_name) = extract_pure_env_ref(hv) {
                    env_headers.insert(hk.clone(), var_name.to_string());
                } else {
                    static_headers.insert(hk.clone(), hv.clone());
                }
            }

            if let Some(bvar) = bearer_env {
                tbl.insert("bearer_token_env_var", toml_edit::value(bvar));
            }
            if !static_headers.is_empty() {
                let mut ht = Table::new();
                for (k, v) in static_headers {
                    ht.insert(&k, toml_edit::value(v));
                }
                tbl.insert("http_headers", Item::Table(ht));
            }
            if !env_headers.is_empty() {
                let mut eht = Table::new();
                for (k, v) in env_headers {
                    eht.insert(&k, toml_edit::value(v));
                }
                tbl.insert("env_http_headers", Item::Table(eht));
            }
            if let Some(oa) = oauth {
                let mut ot = Table::new();
                if let Some(ref cid) = oa.client_id {
                    ot.insert("client_id", toml_edit::value(cid.as_str()));
                }
                if let Some(ref csec) = oa.client_secret {
                    ot.insert("client_secret", toml_edit::value(csec.as_str()));
                }
                if let Some(port) = oa.callback_port {
                    ot.insert("callback_port", toml_edit::value(i64::from(port)));
                }
                if let Some(ref cb) = oa.callback_url {
                    ot.insert("callback_url", toml_edit::value(cb.as_str()));
                }
                if !ot.is_empty() {
                    tbl.insert("oauth", Item::Table(ot));
                }
            }
        }
        CanonicalMcpTransport::Sse { url, headers } => {
            if !opts.bridge_sse {
                return Err(format!(
                    "MCP server '{}' uses legacy 'sse' transport which Codex does not support natively (re-run with --bridge-sse to wrap via `npx -y mcp-remote`)",
                    server.name
                ));
            }
            tbl.insert("command", toml_edit::value("npx"));
            let mut arr = Array::new();
            for a in sse_bridge_stdio_args(url, headers) {
                arr.push(a);
            }
            tbl.insert("args", Item::Value(TomlValue::Array(arr)));
            warnings.push(format!(
                "MCP server '{}': bridged legacy 'sse' server via `npx -y mcp-remote`",
                server.name
            ));
        }
        CanonicalMcpTransport::Ws { .. } => {
            return Err(format!(
                "MCP server '{}' uses WebSocket ('ws') transport which is not supported in Codex",
                server.name
            ));
        }
    }

    if let Some(secs) = effective.timeout_seconds {
        if secs > 0 {
            tbl.insert("tool_timeout_sec", toml_edit::value(secs));
        }
    }
    if effective.disabled {
        tbl.insert("enabled", toml_edit::value(false));
    }
    if !effective.enabled_tools.is_empty() {
        let mut arr = Array::new();
        for t in &effective.enabled_tools {
            arr.push(t.as_str());
        }
        tbl.insert("enabled_tools", Item::Value(TomlValue::Array(arr)));
    }
    if !effective.disabled_tools.is_empty() {
        let mut arr = Array::new();
        for t in &effective.disabled_tools {
            arr.push(t.as_str());
        }
        tbl.insert("disabled_tools", Item::Value(TomlValue::Array(arr)));
    }

    Ok((tbl, warnings))
}

/// Canonical deterministic hash of a TOML table's semantic content (ignoring whitespace/comments).
fn hash_toml_table(tbl: &Table) -> String {
    hash_toml_table_like(tbl)
}

fn hash_toml_table_like(tbl: &dyn toml_edit::TableLike) -> String {
    let val = toml_table_to_json(tbl);
    let bytes = serde_json::to_vec(&val).unwrap_or_default();
    hash_bytes(&bytes)
}

fn toml_table_to_json(tbl: &dyn toml_edit::TableLike) -> serde_json::Value {
    let mut map = BTreeMap::new();
    for (k, item) in tbl.iter() {
        map.insert(k.to_string(), toml_item_to_json(item));
    }
    serde_json::Value::Object(map.into_iter().collect())
}

fn toml_item_to_json(item: &Item) -> serde_json::Value {
    match item {
        Item::Value(v) => toml_val_to_json(v),
        Item::Table(t) => toml_table_to_json(t),
        Item::ArrayOfTables(aot) => {
            serde_json::Value::Array(aot.iter().map(|t| toml_table_to_json(t)).collect())
        }
        Item::None => serde_json::Value::Null,
    }
}

fn toml_val_to_json(val: &TomlValue) -> serde_json::Value {
    match val {
        TomlValue::String(s) => serde_json::Value::String(s.value().clone()),
        TomlValue::Integer(i) => serde_json::Value::Number((*i.value()).into()),
        TomlValue::Float(f) => serde_json::Number::from_f64(*f.value())
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        TomlValue::Boolean(b) => serde_json::Value::Bool(*b.value()),
        TomlValue::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(toml_val_to_json).collect())
        }
        TomlValue::InlineTable(it) => toml_table_to_json(it),
        TomlValue::Datetime(dt) => serde_json::Value::String(dt.value().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_http_mcp_maps_bearer_and_env_headers_roundtrip() {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            "Bearer ${GITHUB_PAT}".to_string(),
        );
        headers.insert("X-Tenant".to_string(), "${TENANT_ID}".to_string());
        headers.insert("X-Static".to_string(), "fixed-val".to_string());

        let srv = CanonicalMcpServer {
            name: "github".to_string(),
            transport: CanonicalMcpTransport::StreamableHttp {
                url: "https://api.githubcopilot.com/mcp/".to_string(),
                headers,
                oauth: None,
                oauth_disabled: false,
            },
            timeout_seconds: Some(120),
            disabled: true,
            enabled_tools: vec![],
            disabled_tools: vec![],
            description: None,
            source_warnings: vec![],
        };

        let (tbl, warnings) = build_codex_mcp_table(&srv, &AdapterWriteOptions::default()).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(tbl["bearer_token_env_var"].as_str(), Some("GITHUB_PAT"));
        assert_eq!(
            tbl["env_http_headers"].as_table().unwrap()["X-Tenant"].as_str(),
            Some("TENANT_ID")
        );
        assert_eq!(
            tbl["http_headers"].as_table().unwrap()["X-Static"].as_str(),
            Some("fixed-val")
        );
        assert_eq!(tbl["tool_timeout_sec"].as_integer(), Some(120));
        assert_eq!(tbl["enabled"].as_bool(), Some(false));

        // Round-trip read back into canonical
        let parsed = parse_codex_mcp_table("github", &tbl).unwrap();
        assert!(parsed.disabled);
        assert_eq!(parsed.timeout_seconds, Some(120));
        match parsed.transport {
            CanonicalMcpTransport::StreamableHttp { headers, .. } => {
                assert_eq!(
                    headers.get("Authorization").map(String::as_str),
                    Some("Bearer ${GITHUB_PAT}")
                );
                assert_eq!(
                    headers.get("X-Tenant").map(String::as_str),
                    Some("${TENANT_ID}")
                );
                assert_eq!(
                    headers.get("X-Static").map(String::as_str),
                    Some("fixed-val")
                );
            }
            _ => panic!("expected http"),
        }
    }

    #[test]
    fn codex_agent_toml_renders_required_fields() {
        let agent = CanonicalAgent {
            name: "pr_explorer".to_string(),
            description: "Explores PRs".to_string(),
            body: "Inspect diffs carefully.\n".to_string(),
            model_tier: Some(ModelTier::Fast),
            raw_model: None,
            reasoning_effort: Some("high".to_string()),
            policy: None,
            mode: AgentMode::Subagent,
            tools: vec![],
            disallowed_tools: vec![],
            skills: vec![],
            inline_mcp_servers: BTreeMap::new(),
            source_warnings: vec![],
        };

        let (bytes, _) = render_codex_agent_toml(&agent).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let doc = text.parse::<DocumentMut>().unwrap();
        assert_eq!(doc["name"].as_str(), Some("pr_explorer"));
        assert_eq!(doc["description"].as_str(), Some("Explores PRs"));
        assert_eq!(doc["model"].as_str(), Some("gpt-6-luna"));
        assert_eq!(doc["model_reasoning_effort"].as_str(), Some("high"));
        assert!(doc["developer_instructions"]
            .as_str()
            .unwrap()
            .contains("Inspect diffs"));
    }

    #[test]
    fn codex_clear_all_mcp_servers_preserves_comments_and_other_tables() {
        let tmp = tempfile::TempDir::new().unwrap();
        let codex_home = tmp.path().join(".codex");
        fs::create_dir_all(&codex_home).unwrap();
        let cfg = codex_home.join("config.toml");
        fs::write(
            &cfg,
            "# User header comment\nmodel = \"gpt-6\"\n\n[projects.\"/repo\"]\ntrust_level = \"trusted\"\n\n[plugins.foo]\nenabled = true\n\n[mcp_servers.alpha]\ncommand = \"a\"\n\n[mcp_servers.beta]\nurl = \"https://example.com\"\n",
        )
        .unwrap();

        let paths = HarnessPaths {
            harness: Harness::Codex,
            scope_label: "global".to_string(),
            is_global: true,
            root_dir: codex_home.clone(),
            skills_dir: tmp.path().join(".agents/skills"),
            extra_read_skills_dirs: vec![],
            commands_dir: None,
            agents_dir: codex_home.join("agents"),
            mcp_file: cfg.clone(),
            plugins_dir: codex_home.join("plugins/cache"),
            plugin_registry_file: None,
            plugin_config_file: Some(cfg.clone()),
            claude_json: None,
            local_project_key: None,
            settings_files: vec![],
            cli_skills_dir: None,
            shared_gemini_skills_dir: None,
            workspace_root: None,
            instructions_file: codex_home.join("AGENTS.md"),
            instructions_read_candidates: vec![codex_home.join("AGENTS.md")],
            plugin_marketplaces_dir: None,
        };

        let adapter = CodexAdapter;
        let (eff_file, listed, note) = adapter.list_cleanable_mcp_servers(&paths).unwrap();
        assert_eq!(eff_file, cfg);
        assert_eq!(listed, vec!["alpha", "beta"]);
        assert!(note.unwrap().contains("[mcp_servers]"));

        let removed = adapter.clear_all_mcp_servers(&paths, false).unwrap();
        assert_eq!(removed, vec!["alpha", "beta"]);

        let after = fs::read_to_string(&cfg).unwrap();
        assert!(after.contains("# User header comment"));
        assert!(after.contains("model = \"gpt-6\""));
        assert!(after.contains("[projects.\"/repo\"]"));
        assert!(after.contains("[plugins.foo]"));
        assert!(!after.contains("mcp_servers"));
        assert!(!after.contains("alpha"));
        assert!(!after.contains("beta"));
        assert!(after.parse::<DocumentMut>().is_ok());
    }
}
