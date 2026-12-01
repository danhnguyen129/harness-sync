use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use serde_json::{Map, Value};
use serde_yaml::Mapping;

use crate::adapters::plugins::{
    apply_dir_plugins_sync, extract_manifest_metadata, infer_is_lsp_plugin,
    inspect_dir_plugin_target, load_plugin_contents_from_dir, stage_agy_plugin, ReadPluginsResult,
};
use crate::adapters::{
    apply_agent_files_sync, apply_json_mcp_map_merge, discover_standard_skill_dirs,
    list_cleanable_dir_entries, read_json_object_or_empty, remove_dir_entries_safely,
    render_standard_skill_md, sse_bridge_stdio_args, validate_agent_name, write_sorted_json_object,
    AdapterReadOptions, AdapterWriteOptions, HarnessAdapter, ReadAgentsResult, ReadMcpResult,
    ReadSkillsResult,
};
use crate::cli::AgentLayout;
use crate::error::SyncError;
use crate::frontmatter::{
    get_str, get_val, insert_str, parse_markdown, parse_string_or_list, serialize_markdown,
};
use crate::fs_utils::{hash_bytes, is_same_path};
use crate::model::{
    canonical_mcp_has_env_placeholders, expand_canonical_mcp_env, AgentMode, CanonicalAgent,
    CanonicalMcpServer, CanonicalMcpTransport, CanonicalOAuth, CanonicalPlugin, CanonicalSkill,
    CanonicalTool, CategoryReport, ExecutionPolicy, Harness, ModelTier,
};
use crate::paths::HarnessPaths;
use crate::state::SyncManifest;
use crate::status::{DiagnosticIssue, DiagnosticSeverity};

pub struct AgyAdapter;

impl HarnessAdapter for AgyAdapter {
    fn harness(&self) -> Harness {
        Harness::Agy
    }

    fn read_skills(
        &self,
        paths: &HarnessPaths,
        _opts: &AdapterReadOptions,
    ) -> Result<ReadSkillsResult, SyncError> {
        let mut res = ReadSkillsResult::default();
        discover_standard_skill_dirs(&paths.skills_dir, &[], &mut res.skills, &mut res.warnings)?;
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

        let mut entries: Vec<PathBuf> = fs::read_dir(&paths.agents_dir)
            .map_err(|e| SyncError::io(&paths.agents_dir, e))?
            .filter_map(|e| e.ok().map(|de| de.path()))
            .collect();
        entries.sort();

        for entry in entries {
            let Some(fname) = entry.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if fname.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::metadata(&entry) else {
                continue;
            };
            let md_path = if meta.is_file() && entry.extension().is_some_and(|e| e == "md") {
                entry.clone()
            } else if meta.is_dir() && entry.join("agent.md").is_file() {
                entry.join("agent.md")
            } else {
                continue;
            };

            let raw = fs::read_to_string(&md_path).map_err(|e| SyncError::io(&md_path, e))?;
            let parsed = match parse_markdown(&raw) {
                Ok(p) => p,
                Err(e) => {
                    res.warnings.push(format!(
                        "Skipped Antigravity agent {}: invalid YAML ({e})",
                        md_path.display()
                    ));
                    continue;
                }
            };
            let Some(fm) = parsed.frontmatter else {
                continue;
            };
            let fallback_name = if meta.is_dir() {
                fname.to_string()
            } else {
                entry
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(fname)
                    .to_string()
            };
            let name = get_str(&fm, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&fallback_name)
                .to_string();
            if let Some(reason) = validate_agent_name(&name) {
                res.warnings
                    .push(format!("Skipped Antigravity agent '{name}': {reason}"));
                continue;
            }
            let description = get_str(&fm, "description")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Antigravity custom agent")
                .to_string();

            let model_tier =
                get_str(&fm, "model").map(|m| match m.trim().to_ascii_lowercase().as_str() {
                    "flash" => ModelTier::Fast,
                    "pro" => ModelTier::Pro,
                    _ => ModelTier::Inherit,
                });
            let policy = get_str(&fm, "commandExecutionPolicy").map(|p| match p.trim() {
                "off" => ExecutionPolicy::ReadOnly,
                "auto" => ExecutionPolicy::Auto,
                "eager" => ExecutionPolicy::FullAccess,
                _ => ExecutionPolicy::Sandbox,
            });
            let tools = get_val(&fm, "tools")
                .map(|v| {
                    parse_string_or_list(v, false)
                        .into_iter()
                        .map(|t| parse_agy_tool(&t))
                        .collect()
                })
                .unwrap_or_default();
            let skills = get_val(&fm, "skills")
                .map(|v| {
                    parse_string_or_list(v, false)
                        .into_iter()
                        .map(|s| s.strip_prefix("skills/").unwrap_or(&s).to_string())
                        .collect()
                })
                .unwrap_or_default();

            let mut inline_mcp_servers = BTreeMap::new();
            if let Some(mcp_seq) = get_val(&fm, "mcpServers").and_then(|v| v.as_sequence()) {
                for item in mcp_seq {
                    if let Some(m) = item.as_mapping() {
                        for (k, v) in m {
                            if let (Some(sname), Ok(jval)) = (k.as_str(), serde_json::to_value(v)) {
                                if let Ok(srv) = parse_agy_mcp_entry(sname, &jval) {
                                    inline_mcp_servers.insert(sname.to_string(), srv);
                                }
                            }
                        }
                    }
                }
            }

            let main_flag = get_val(&fm, "mainAgent")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let sub_flag = get_val(&fm, "subagent")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let mode = match (main_flag, sub_flag) {
                (false, true) => AgentMode::Subagent,
                (true, false) => AgentMode::Primary,
                _ => AgentMode::All,
            };

            res.agents.insert(
                name.clone(),
                CanonicalAgent {
                    name,
                    description,
                    body: parsed.body,
                    model_tier,
                    raw_model: get_str(&fm, "model").map(|s| s.to_string()),
                    reasoning_effort: None,
                    policy,
                    mode,
                    tools,
                    disallowed_tools: Vec::new(),
                    skills,
                    inline_mcp_servers,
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
            "md",
            true,
            manifest,
            opts,
            |agent| render_agy_agent(agent, opts),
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
        let root = read_json_object_or_empty(&paths.mcp_file)?;
        if let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) {
            for (name, cfg) in servers {
                match parse_agy_mcp_entry(name, cfg) {
                    Ok(srv) => {
                        res.servers.insert(name.clone(), srv);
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
        let mut root = read_json_object_or_empty(&paths.mcp_file)?;
        let existing_val = root
            .remove("mcpServers")
            .unwrap_or_else(|| Value::Object(Map::new()));
        let mut target_servers: BTreeMap<String, Value> = match existing_val {
            Value::Object(m) => m.into_iter().collect(),
            _ => BTreeMap::new(),
        };

        let (report, dirty) = apply_json_mcp_map_merge(
            servers,
            &mut target_servers,
            &paths.mcp_file,
            manifest,
            opts,
            |srv| Ok(render_agy_mcp_entry(srv, opts)),
        )?;

        if dirty && !opts.dry_run {
            let servers_map: Map<String, Value> = target_servers.into_iter().collect();
            root.insert("mcpServers".to_string(), Value::Object(servers_map));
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
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::metadata(&p) else {
                continue;
            };
            if meta.is_file() && p.extension().is_some_and(|e| e == "md") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    set.insert(stem.to_string());
                }
            } else if meta.is_dir() && p.join("agent.md").is_file() {
                set.insert(name.to_string());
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
        let (bytes, _) = render_agy_agent(agent, opts)?;
        let target = match opts.agent_layout {
            AgentLayout::Flat => paths.agents_dir.join(format!("{}.md", agent.name)),
            AgentLayout::Dir => paths.agents_dir.join(&agent.name).join("agent.md"),
        };
        Ok((target, bytes))
    }

    fn read_target_mcp_hashes(
        &self,
        paths: &HarnessPaths,
    ) -> Result<BTreeMap<String, String>, SyncError> {
        let mut out = BTreeMap::new();
        if !paths.mcp_file.is_file() {
            return Ok(out);
        }
        let root = read_json_object_or_empty(&paths.mcp_file)?;
        if let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) {
            for (k, v) in servers {
                out.insert(k.clone(), hash_bytes(&serde_json::to_vec(v)?));
            }
        }
        Ok(out)
    }

    fn preview_mcp_hash(
        &self,
        server: &CanonicalMcpServer,
        opts: &AdapterWriteOptions,
    ) -> Result<Option<String>, SyncError> {
        match render_agy_mcp_entry(server, opts) {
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
            if let Err(e) = read_json_object_or_empty(&paths.mcp_file) {
                issues.push(DiagnosticIssue {
                    scope: scope.clone(),
                    category: "mcp".to_string(),
                    severity: DiagnosticSeverity::Error,
                    path: Some(paths.mcp_file.clone()),
                    message: e.to_string(),
                });
            }
        }
        if paths.plugins_dir.is_dir() {
            if let Ok(names) = list_cleanable_dir_entries(&paths.plugins_dir, &[]) {
                for name in names {
                    let pdir = paths.plugins_dir.join(&name);
                    if !fs::metadata(&pdir).is_ok_and(|m| m.is_dir()) {
                        continue;
                    }
                    let mpath = [
                        pdir.join("plugin.json"),
                        pdir.join(".antigravity-plugin/plugin.json"),
                        pdir.join(".gemini-plugin/plugin.json"),
                    ]
                    .into_iter()
                    .find(|p| p.is_file());
                    match mpath {
                        None => issues.push(DiagnosticIssue {
                            scope: scope.clone(),
                            category: "plugins".to_string(),
                            severity: DiagnosticSeverity::Warning,
                            path: Some(pdir),
                            message: format!(
                                "Plugin folder '{name}' is missing plugin.json (ignored by Antigravity)"
                            ),
                        }),
                        Some(mp) => {
                            if let Err(e) = read_json_object_or_empty(&mp) {
                                issues.push(DiagnosticIssue {
                                    scope: scope.clone(),
                                    category: "plugins".to_string(),
                                    severity: DiagnosticSeverity::Error,
                                    path: Some(mp),
                                    message: e.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
        if paths.instructions_file.is_file() {
            if let Ok(meta) = fs::metadata(&paths.instructions_file) {
                if meta.len() > 24_000 {
                    issues.push(DiagnosticIssue {
                        scope: scope.clone(),
                        category: "instructions".to_string(),
                        severity: DiagnosticSeverity::Warning,
                        path: Some(paths.instructions_file.clone()),
                        message: format!(
                            "Instruction file is {} bytes; Antigravity caps rule files at 24,000 bytes",
                            meta.len()
                        ),
                    });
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
            let root = read_json_object_or_empty(&paths.mcp_file)?;
            if let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) {
                names.extend(servers.keys().cloned());
            }
        }
        names.sort();
        Ok((paths.mcp_file.clone(), names, None))
    }

    fn clear_all_mcp_servers(
        &self,
        paths: &HarnessPaths,
        dry_run: bool,
    ) -> Result<Vec<String>, SyncError> {
        if !paths.mcp_file.is_file() {
            return Ok(Vec::new());
        }
        let mut root = read_json_object_or_empty(&paths.mcp_file)?;
        let mut removed: Vec<String> = root
            .get("mcpServers")
            .and_then(|v| v.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        removed.sort();
        if !dry_run && !removed.is_empty() {
            root.insert("mcpServers".to_string(), Value::Object(Map::new()));
            write_sorted_json_object(&paths.mcp_file, root)?;
        }
        Ok(removed)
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

        // Read enablement overrides from `~/.gemini/config/config.json` (`plugins.<dir>.enabled`)
        let mut config_enabled: BTreeMap<String, bool> = BTreeMap::new();
        if let Some(ref cfg_path) = paths.plugin_config_file {
            if cfg_path.is_file() {
                if let Ok(cfg) = read_json_object_or_empty(cfg_path) {
                    if let Some(pmap) = cfg.get("plugins").and_then(|v| v.as_object()) {
                        for (k, v) in pmap {
                            if let Some(en) = v.get("enabled").and_then(|b| b.as_bool()) {
                                config_enabled.insert(k.clone(), en);
                            }
                        }
                    }
                }
            }
        }

        let dir_names = list_cleanable_dir_entries(&paths.plugins_dir, &[])?;
        for dir_name in dir_names {
            let plug_dir = paths.plugins_dir.join(&dir_name);
            if !fs::metadata(&plug_dir).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            let manifest_path = [
                plug_dir.join("plugin.json"),
                plug_dir.join(".antigravity-plugin").join("plugin.json"),
                plug_dir.join(".gemini-plugin").join("plugin.json"),
            ]
            .into_iter()
            .find(|p| p.is_file());

            let Some(mpath) = manifest_path else {
                res.warnings.push(format!(
                    "Skipped Antigravity plugin folder '{dir_name}' in {} (missing plugin.json; ignored by Antigravity)",
                    paths.plugins_dir.display()
                ));
                continue;
            };

            let manifest_obj = match read_json_object_or_empty(&mpath) {
                Ok(m) => m,
                Err(e) => {
                    res.warnings.push(format!(
                        "Skipped Antigravity plugin '{dir_name}': invalid plugin.json ({e})"
                    ));
                    continue;
                }
            };

            let manifest_disabled = manifest_obj
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let enabled = config_enabled
                .get(&dir_name)
                .copied()
                .unwrap_or(!manifest_disabled);

            if !enabled && !opts.include_disabled_plugins {
                res.warnings.push(format!(
                    "Skipped disabled Antigravity plugin '{dir_name}' (pass --include-disabled-plugins to include)"
                ));
                continue;
            }

            let (name, version, description, author, homepage, repository, license, keywords) =
                extract_manifest_metadata(Some(&manifest_obj), &dir_name, "1.0.0");
            let contents = load_plugin_contents_from_dir(
                &plug_dir,
                Some(&manifest_obj),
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
        let plugins_dir = dst_paths.plugins_dir.clone();
        apply_dir_plugins_sync(
            plugins,
            Harness::Agy,
            &existing_names,
            manifest,
            opts,
            |plugin| (plugins_dir.join(&plugin.name), None),
            |plugin, stage_dir| stage_agy_plugin(plugin, stage_dir, opts),
            |_plugin, _target_dir| Ok(()),
            |name, _managed| {
                let p = plugins_dir.join(name);
                if p.exists() {
                    remove_dir_entries_safely(&plugins_dir, &[name.to_string()])?;
                }
                Ok(())
            },
        )
    }

    fn list_target_plugin_names(&self, paths: &HarnessPaths) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        let Ok(names) = list_cleanable_dir_entries(&paths.plugins_dir, &[]) else {
            return set;
        };
        for name in names {
            let p = paths.plugins_dir.join(&name);
            if p.join("plugin.json").is_file()
                || p.join(".antigravity-plugin/plugin.json").is_file()
                || p.join(".gemini-plugin/plugin.json").is_file()
            {
                set.insert(name);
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
        let target_dir = dst_paths.plugins_dir.join(&plugin.name);
        inspect_dir_plugin_target(plugin, &target_dir, None, |p, stage| {
            stage_agy_plugin(p, stage, opts)
        })
    }
}

pub fn parse_agy_tool(raw: &str) -> CanonicalTool {
    match raw.trim() {
        "read_file" | "view_file" => CanonicalTool::Read,
        "write_file" => CanonicalTool::Write,
        "edit_file" | "replace_file_content" => CanonicalTool::Edit,
        "run_command" => CanonicalTool::Shell,
        "grep_search" => CanonicalTool::Search,
        "search_web" => CanonicalTool::WebSearch,
        "invoke_subagent" => CanonicalTool::Subagent,
        "send_message" => CanonicalTool::SendMessage,
        "ask_question" => CanonicalTool::AskUser,
        other => CanonicalTool::Raw(other.to_string()),
    }
}

/// Verified Antigravity CLI tool names only (prevents Antigravity's documented hang on unmapped tool names).
pub fn map_canonical_tool_to_agy(tool: &CanonicalTool) -> Option<&'static str> {
    match tool {
        CanonicalTool::Read => Some("read_file"),
        CanonicalTool::Write => Some("write_file"),
        CanonicalTool::Edit => Some("edit_file"),
        CanonicalTool::Shell => Some("run_command"),
        CanonicalTool::WebSearch => Some("search_web"),
        CanonicalTool::Subagent => Some("invoke_subagent"),
        CanonicalTool::SendMessage => Some("send_message"),
        CanonicalTool::AskUser => Some("ask_question"),
        _ => None,
    }
}

fn tool_display(tool: &CanonicalTool) -> String {
    match tool {
        CanonicalTool::Read => "Read".to_string(),
        CanonicalTool::Write => "Write".to_string(),
        CanonicalTool::Edit => "Edit".to_string(),
        CanonicalTool::Shell => "Bash".to_string(),
        CanonicalTool::Search => "Grep".to_string(),
        CanonicalTool::Glob => "Glob".to_string(),
        CanonicalTool::ListDir => "Ls".to_string(),
        CanonicalTool::WebFetch => "WebFetch".to_string(),
        CanonicalTool::WebSearch => "WebSearch".to_string(),
        CanonicalTool::Subagent => "Agent".to_string(),
        CanonicalTool::SendMessage => "SendMessage".to_string(),
        CanonicalTool::AskUser => "AskUserQuestion".to_string(),
        CanonicalTool::Raw(s) => s.clone(),
    }
}

pub fn render_agy_agent(
    agent: &CanonicalAgent,
    opts: &AdapterWriteOptions,
) -> Result<(Vec<u8>, Vec<String>), SyncError> {
    let mut warnings = agent.source_warnings.clone();
    let mut out_fm = Mapping::new();

    insert_str(&mut out_fm, "name", &agent.name);
    insert_str(&mut out_fm, "description", &agent.description);

    let (main_flag, sub_flag) = match agent.mode {
        AgentMode::Subagent => (false, true),
        AgentMode::Primary => (true, false),
        AgentMode::All => (true, true),
    };
    out_fm.insert(
        serde_yaml::Value::String("subagent".to_string()),
        serde_yaml::Value::Bool(sub_flag),
    );
    out_fm.insert(
        serde_yaml::Value::String("mainAgent".to_string()),
        serde_yaml::Value::Bool(main_flag),
    );

    if let Some(tier) = agent.model_tier {
        let agy_model = match tier {
            ModelTier::Fast => "flash",
            ModelTier::Balanced | ModelTier::Pro => "pro",
            ModelTier::Inherit => "inherit",
        };
        insert_str(&mut out_fm, "model", agy_model);
    }

    if let Some(policy) = agent.policy {
        let agy_policy = match policy {
            ExecutionPolicy::ReadOnly => "off",
            ExecutionPolicy::Sandbox => "sandbox",
            ExecutionPolicy::Auto => "auto",
            ExecutionPolicy::FullAccess => "eager",
        };
        insert_str(&mut out_fm, "commandExecutionPolicy", agy_policy);
    }

    // CRITICAL: Antigravity hangs on unmapped tool names; omit `tools` unless `--map-tools`
    if !agent.tools.is_empty() {
        if !opts.map_tools {
            let names: Vec<String> = agent.tools.iter().map(tool_display).collect();
            warnings.push(format!(
                "Agent '{}': omitted source 'tools' [{}] for Antigravity safety (unmapped tool names can hang AGY subagents; pass --map-tools to translate known tools)",
                agent.name,
                names.join(", ")
            ));
        } else {
            let mut mapped = Vec::new();
            let mut unmapped = Vec::new();
            for t in &agent.tools {
                if let Some(at) = map_canonical_tool_to_agy(t) {
                    if !mapped.contains(&at) {
                        mapped.push(at);
                    }
                } else {
                    unmapped.push(tool_display(t));
                }
            }
            if !unmapped.is_empty() {
                warnings.push(format!(
                    "Agent '{}': dropped unmapped tool(s) [{}]",
                    agent.name,
                    unmapped.join(", ")
                ));
            }
            if !mapped.is_empty() {
                let seq = mapped
                    .into_iter()
                    .map(|s| serde_yaml::Value::String(s.to_string()))
                    .collect();
                out_fm.insert(
                    serde_yaml::Value::String("tools".to_string()),
                    serde_yaml::Value::Sequence(seq),
                );
            }
        }
    }

    if !agent.disallowed_tools.is_empty() {
        let denied: Vec<String> = agent.disallowed_tools.iter().map(tool_display).collect();
        warnings.push(format!(
            "Agent '{}': Antigravity has no 'disallowedTools' frontmatter field; omitted [{}]",
            agent.name,
            denied.join(", ")
        ));
    }

    if !agent.skills.is_empty() {
        let seq = agent
            .skills
            .iter()
            .map(|s| {
                if s.contains('/') {
                    serde_yaml::Value::String(s.clone())
                } else {
                    serde_yaml::Value::String(format!("skills/{s}"))
                }
            })
            .collect();
        out_fm.insert(
            serde_yaml::Value::String("skills".to_string()),
            serde_yaml::Value::Sequence(seq),
        );
    }

    if !agent.inline_mcp_servers.is_empty() {
        let mut agy_mcps = Vec::new();
        for (sname, srv) in &agent.inline_mcp_servers {
            match render_agy_mcp_entry(srv, opts) {
                Ok((val, mw)) => {
                    warnings.extend(mw);
                    if let Ok(yaml_val) = serde_yaml::to_value(&val) {
                        let mut wrap = Mapping::new();
                        wrap.insert(serde_yaml::Value::String(sname.clone()), yaml_val);
                        agy_mcps.push(serde_yaml::Value::Mapping(wrap));
                    }
                }
                Err(reason) => {
                    warnings.push(format!("Agent '{}': skipped inline {reason}", agent.name))
                }
            }
        }
        if !agy_mcps.is_empty() {
            out_fm.insert(
                serde_yaml::Value::String("mcpServers".to_string()),
                serde_yaml::Value::Sequence(agy_mcps),
            );
        }
    }

    let serialized = serialize_markdown(&out_fm, &agent.body)?;
    Ok((serialized.into_bytes(), warnings))
}

pub fn parse_agy_mcp_entry(name: &str, entry: &Value) -> Result<CanonicalMcpServer, String> {
    let Some(obj) = entry.as_object() else {
        return Err(format!("AGY MCP server '{name}' is not a JSON object"));
    };

    let transport = if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
        let args = obj
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let env = obj
            .get("env")
            .and_then(|v| v.as_object())
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = obj
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        CanonicalMcpTransport::Stdio {
            command: cmd.to_string(),
            args,
            env,
            cwd,
        }
    } else if let Some(url) = obj
        .get("serverUrl")
        .or_else(|| obj.get("url"))
        .and_then(|v| v.as_str())
    {
        let headers = obj
            .get("headers")
            .and_then(|v| v.as_object())
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let oauth = obj
            .get("oauth")
            .and_then(|v| v.as_object())
            .map(|oa| CanonicalOAuth {
                client_id: oa
                    .get("clientId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                client_secret: oa
                    .get("clientSecret")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                callback_port: None,
                callback_url: None,
            });
        CanonicalMcpTransport::StreamableHttp {
            url: url.to_string(),
            headers,
            oauth,
            oauth_disabled: false,
        }
    } else {
        return Err(format!(
            "AGY MCP server '{name}' has neither 'command' nor 'serverUrl'/'url'"
        ));
    };

    let timeout_seconds = obj.get("timeoutSeconds").and_then(|v| v.as_i64());
    let disabled = obj
        .get("disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let enabled_tools = obj
        .get("enabledTools")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let disabled_tools = obj
        .get("disabledTools")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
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

pub fn render_agy_mcp_entry(
    server: &CanonicalMcpServer,
    opts: &AdapterWriteOptions,
) -> Result<(Value, Vec<String>), String> {
    let mut warnings = Vec::new();
    let effective = if opts.expand_env {
        let (expanded, unset) = expand_canonical_mcp_env(server, &|k| std::env::var(k).ok());
        if !unset.is_empty() {
            warnings.push(format!(
                "MCP server '{}': unset environment variable(s) without default kept literal: {}",
                server.name,
                unset.join(", ")
            ));
        }
        expanded
    } else {
        if canonical_mcp_has_env_placeholders(server) {
            warnings.push(format!(
                "MCP server '{}' contains ${{VAR}} placeholder(s); Antigravity does not expand ${{VAR:-default}} syntax automatically (pass --expand-env to resolve at sync time)",
                server.name
            ));
        }
        server.clone()
    };

    let mut out = BTreeMap::<String, Value>::new();
    match &effective.transport {
        CanonicalMcpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            out.insert("command".to_string(), Value::String(command.clone()));
            if !args.is_empty() {
                out.insert(
                    "args".to_string(),
                    Value::Array(args.iter().cloned().map(Value::String).collect()),
                );
            }
            if !env.is_empty() {
                let m: Map<String, Value> = env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                out.insert("env".to_string(), Value::Object(m));
            }
            if let Some(c) = cwd {
                out.insert("cwd".to_string(), Value::String(c.clone()));
            }
        }
        CanonicalMcpTransport::StreamableHttp {
            url,
            headers,
            oauth,
            ..
        } => {
            out.insert("serverUrl".to_string(), Value::String(url.clone()));
            if !headers.is_empty() {
                let m: Map<String, Value> = headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                out.insert("headers".to_string(), Value::Object(m));
            }
            if let Some(oa) = oauth {
                let mut om = Map::new();
                if let Some(ref cid) = oa.client_id {
                    om.insert("clientId".to_string(), Value::String(cid.clone()));
                }
                if let Some(ref csec) = oa.client_secret {
                    om.insert("clientSecret".to_string(), Value::String(csec.clone()));
                }
                if oa.callback_port.is_some() {
                    warnings.push(format!(
                        "MCP server '{}': dropped 'oauth.callbackPort' (Antigravity uses its fixed OAuth callback URI)",
                        server.name
                    ));
                }
                if !om.is_empty() {
                    out.insert("oauth".to_string(), Value::Object(om));
                }
            }
        }
        CanonicalMcpTransport::Sse { url, headers } => {
            if !opts.bridge_sse {
                return Err(format!(
                    "MCP server '{}' uses legacy 'sse' transport which Antigravity does not support natively (re-run with --bridge-sse to wrap via `npx -y mcp-remote`)",
                    server.name
                ));
            }
            let bridge_args = sse_bridge_stdio_args(url, headers);
            out.insert("command".to_string(), Value::String("npx".to_string()));
            out.insert(
                "args".to_string(),
                Value::Array(bridge_args.into_iter().map(Value::String).collect()),
            );
            warnings.push(format!(
                "MCP server '{}': bridged legacy 'sse' server via `npx -y mcp-remote`",
                server.name
            ));
        }
        CanonicalMcpTransport::Ws { .. } => {
            return Err(format!(
                "MCP server '{}' uses WebSocket ('ws') transport which is not supported in Antigravity",
                server.name
            ));
        }
    }

    if let Some(secs) = effective.timeout_seconds {
        out.insert("timeoutSeconds".to_string(), Value::Number(secs.into()));
    }
    if effective.disabled {
        out.insert("disabled".to_string(), Value::Bool(true));
    }
    if !effective.enabled_tools.is_empty() {
        out.insert(
            "enabledTools".to_string(),
            Value::Array(
                effective
                    .enabled_tools
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if !effective.disabled_tools.is_empty() {
        out.insert(
            "disabledTools".to_string(),
            Value::Array(
                effective
                    .disabled_tools
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }

    let map: Map<String, Value> = out.into_iter().collect();
    Ok((Value::Object(map), warnings))
}
