use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::PathBuf;

use serde_json::{Map, Value};
use serde_yaml::Mapping;

use crate::adapters::plugins::{
    apply_dir_plugins_sync, extract_manifest_metadata, infer_is_lsp_plugin,
    inspect_dir_plugin_target, load_plugin_contents_from_dir, stage_pi_plugin, ReadPluginsResult,
};
use crate::adapters::{
    apply_agent_files_sync, apply_json_mcp_map_merge, discover_legacy_commands_as_skills,
    discover_standard_skill_dirs, list_cleanable_dir_entries, read_json_object_or_empty,
    remove_dir_entries_safely, render_standard_skill_md, sse_bridge_stdio_args,
    validate_agent_name, write_sorted_json_object, AdapterReadOptions, AdapterWriteOptions,
    HarnessAdapter, ReadAgentsResult, ReadMcpResult, ReadSkillsResult,
};
use crate::error::SyncError;
use crate::frontmatter::{
    get_str, get_val, insert_str, parse_markdown, parse_string_or_list, serialize_markdown,
};
use crate::fs_utils::{hash_bytes, is_same_path};
use crate::model::{
    expand_canonical_mcp_env, AgentMode, CanonicalAgent, CanonicalMcpServer, CanonicalMcpTransport,
    CanonicalOAuth, CanonicalPlugin, CanonicalSkill, CanonicalTool, CategoryReport, Harness,
    ModelTier,
};
use crate::paths::HarnessPaths;
use crate::state::SyncManifest;
use crate::status::{DiagnosticIssue, DiagnosticSeverity};

pub struct PiAdapter;

impl HarnessAdapter for PiAdapter {
    fn harness(&self) -> Harness {
        Harness::Pi
    }

    fn read_skills(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadSkillsResult, SyncError> {
        let mut res = ReadSkillsResult::default();
        discover_standard_skill_dirs(&paths.skills_dir, &[], &mut res.skills, &mut res.warnings)?;
        if opts.include_commands {
            if let Some(ref prompts_dir) = paths.commands_dir {
                discover_legacy_commands_as_skills(
                    prompts_dir,
                    &mut res.skills,
                    &mut res.warnings,
                )?;
            }
        }
        Ok(res)
    }

    fn render_skill_md(
        &self,
        skill: &CanonicalSkill,
        opts: &AdapterWriteOptions,
    ) -> Result<(Vec<u8>, Vec<String>), SyncError> {
        let (bytes, mut warnings) = render_standard_skill_md(skill, opts.raw_skills, true, true)?;
        // Pi docs: skill names max 64 chars, descriptions max 1024 chars
        if skill.name.len() > 64 {
            warnings.push(format!(
                "Skill '{}': name exceeds Pi's 64-character Agent Skills recommendation",
                skill.name
            ));
        }
        if skill.description.len() > 1024 {
            warnings.push(format!(
                "Skill '{}': description exceeds Pi's 1024-character limit",
                skill.name
            ));
        }
        Ok((bytes, warnings))
    }

    fn read_agents(&self, paths: &HarnessPaths) -> Result<ReadAgentsResult, SyncError> {
        let mut res = ReadAgentsResult::default();
        if !paths.agents_dir.is_dir() {
            return Ok(res);
        }

        let mut files: Vec<PathBuf> = fs::read_dir(&paths.agents_dir)
            .map_err(|e| SyncError::io(&paths.agents_dir, e))?
            .filter_map(|e| e.ok().map(|de| de.path()))
            .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
            .collect();
        files.sort();

        for file_path in files {
            if !fs::metadata(&file_path).is_ok_and(|m| m.is_file()) {
                continue;
            }
            let raw = fs::read_to_string(&file_path).map_err(|e| SyncError::io(&file_path, e))?;
            let parsed = match parse_markdown(&raw) {
                Ok(p) => p,
                Err(e) => {
                    res.warnings.push(format!(
                        "Skipped Pi agent {}: invalid YAML ({e})",
                        file_path.display()
                    ));
                    continue;
                }
            };
            let Some(fm) = parsed.frontmatter else {
                continue;
            };
            let Some(name) = get_str(&fm, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if let Some(reason) = validate_agent_name(name) {
                res.warnings.push(format!(
                    "Skipped Pi agent '{name}' in {}: {reason}",
                    file_path.display()
                ));
                continue;
            }
            let Some(description) = get_str(&fm, "description")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };

            let tools = get_val(&fm, "tools")
                .map(|v| {
                    parse_string_or_list(v, false)
                        .into_iter()
                        .map(|t| parse_pi_tool(&t))
                        .collect()
                })
                .unwrap_or_default();

            let raw_model = get_str(&fm, "model").map(|s| s.trim().to_string());
            let model_tier = raw_model.as_deref().map(parse_pi_model_tier);

            res.agents.insert(
                name.to_string(),
                CanonicalAgent {
                    name: name.to_string(),
                    description: description.to_string(),
                    body: parsed.body,
                    model_tier,
                    raw_model,
                    reasoning_effort: None,
                    policy: None,
                    mode: AgentMode::Subagent,
                    tools,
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
        let mut report = apply_agent_files_sync(
            agents,
            &paths.agents_dir,
            "md",
            false,
            manifest,
            opts,
            render_pi_agent_md,
        )?;
        if !agents.is_empty() {
            report.warnings.push(
                "Note: Pi discovers custom agents in agents/*.md via its official `subagent` extension (install into ~/.pi/agent/extensions/subagent/ if not already enabled)."
                    .to_string(),
            );
        }
        Ok(report)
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
                match parse_pi_mcp_entry(name, cfg) {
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

        // Check Pi's documented `-` vs `_` server name collision rule
        let mut normalized_seen: HashSet<String> = HashSet::new();
        let mut extra_warnings = Vec::new();
        for name in servers.keys() {
            let norm = name.replace('-', "_");
            if !normalized_seen.insert(norm) {
                extra_warnings.push(format!(
                    "MCP server '{name}': Pi treats server names differing only in '-' vs '_' as duplicates"
                ));
            }
        }

        let (mut report, dirty) = apply_json_mcp_map_merge(
            servers,
            &mut target_servers,
            &paths.mcp_file,
            manifest,
            opts,
            |srv| Ok(render_pi_mcp_entry(srv, opts)),
        )?;
        report.warnings.extend(extra_warnings);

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
        _opts: &AdapterWriteOptions,
    ) -> Result<(PathBuf, Vec<u8>), SyncError> {
        let (bytes, _) = render_pi_agent_md(agent)?;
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
        match render_pi_mcp_entry(server, opts) {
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
            match read_json_object_or_empty(&paths.mcp_file) {
                Err(e) => issues.push(DiagnosticIssue {
                    scope,
                    category: "mcp".to_string(),
                    severity: DiagnosticSeverity::Error,
                    path: Some(paths.mcp_file.clone()),
                    message: e.to_string(),
                }),
                Ok(map) => {
                    if let Some(servers) = map.get("mcpServers").and_then(|v| v.as_object()) {
                        for name in servers.keys() {
                            if !is_valid_pi_server_name(name) {
                                issues.push(DiagnosticIssue {
                                    scope: scope.clone(),
                                    category: "mcp".to_string(),
                                    severity: DiagnosticSeverity::Error,
                                    path: Some(paths.mcp_file.clone()),
                                    message: format!(
                                        "Pi MCP server name '{name}' may contain only letters, digits, '_', and '-'"
                                    ),
                                });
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
            let root = read_json_object_or_empty(&paths.mcp_file)?;
            if let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) {
                names.extend(servers.keys().cloned());
            }
        }
        names.sort();
        Ok((
            paths.mcp_file.clone(),
            names,
            Some(
                "Clears only mcpServers entries (preserves other settings in mcp.json)".to_string(),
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
        let mut candidate_dirs: Vec<PathBuf> = Vec::new();
        let mut seen_canon: HashSet<PathBuf> = HashSet::new();

        // 1. Local package paths declared in `settings.json` `"packages"`
        if let Some(ref settings_path) = paths.plugin_config_file {
            if settings_path.is_file() {
                if let Ok(settings) = read_json_object_or_empty(settings_path) {
                    if let Some(pkgs) = settings.get("packages").and_then(|v| v.as_array()) {
                        for item in pkgs {
                            let src = match item {
                                Value::String(s) => Some(s.as_str()),
                                Value::Object(m) => m.get("source").and_then(|v| v.as_str()),
                                _ => None,
                            };
                            let Some(raw) = src.map(str::trim).filter(|s| !s.is_empty()) else {
                                continue;
                            };
                            if raw.starts_with("npm:") || raw.starts_with("git:") {
                                res.warnings.push(format!(
                                    "Skipped remote Pi package '{raw}' (only local directory packages can be cloned offline)"
                                ));
                                continue;
                            }
                            let p = if PathBuf::from(raw).is_absolute() {
                                PathBuf::from(raw)
                            } else {
                                paths.root_dir.join(raw.trim_start_matches("./"))
                            };
                            if p.is_dir() {
                                let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                                if seen_canon.insert(canon) {
                                    candidate_dirs.push(p);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Also scan `<pi_dir>/packages/` directly
        if paths.plugins_dir.is_dir() {
            for name in list_cleanable_dir_entries(&paths.plugins_dir, &[])? {
                let p = paths.plugins_dir.join(&name);
                if fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
                    let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                    if seen_canon.insert(canon) {
                        candidate_dirs.push(p);
                    }
                }
            }
        }

        for pkg_dir in candidate_dirs {
            let fallback_name = pkg_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("pi-package")
                .to_string();
            let pkg_json_path = pkg_dir.join("package.json");
            let manifest_obj = if pkg_json_path.is_file() {
                read_json_object_or_empty(&pkg_json_path).ok()
            } else {
                None
            };
            let (name, version, description, author, homepage, repository, license, keywords) =
                extract_manifest_metadata(manifest_obj.as_ref(), &fallback_name, "1.0.0");
            let contents = load_plugin_contents_from_dir(
                &pkg_dir,
                manifest_obj.as_ref(),
                opts.include_commands,
            )?;
            res.warnings.extend(contents.warnings.clone());
            let is_lsp_plugin =
                infer_is_lsp_plugin(&name, description.as_deref(), &pkg_dir, &contents);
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
                    source_dir: pkg_dir,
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
        let settings_path = dst_paths.plugin_config_file.clone();
        apply_dir_plugins_sync(
            plugins,
            Harness::Pi,
            &existing_names,
            manifest,
            opts,
            |plugin| {
                let rel_spec = format!("./packages/{}", plugin.name);
                (plugins_dir.join(&plugin.name), Some(rel_spec))
            },
            |plugin, stage_dir| stage_pi_plugin(plugin, stage_dir, opts),
            |plugin, _target_dir| {
                if let Some(ref sp) = settings_path {
                    register_pi_local_package(sp, &format!("./packages/{}", plugin.name))?;
                }
                Ok(())
            },
            |name, managed| {
                let p = plugins_dir.join(name);
                if p.exists() {
                    remove_dir_entries_safely(&plugins_dir, &[name.to_string()])?;
                }
                if let Some(ref sp) = settings_path {
                    let spec = managed
                        .registry_key
                        .clone()
                        .unwrap_or_else(|| format!("./packages/{name}"));
                    unregister_pi_local_package(sp, &spec)?;
                }
                Ok(())
            },
        )
    }

    fn list_target_plugin_names(&self, paths: &HarnessPaths) -> BTreeSet<String> {
        list_cleanable_dir_entries(&paths.plugins_dir, &[])
            .unwrap_or_default()
            .into_iter()
            .collect()
    }

    fn list_cleanable_plugins(
        &self,
        paths: &HarnessPaths,
        _include_builtin: bool,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError> {
        let names = list_cleanable_dir_entries(&paths.plugins_dir, &[])?;
        Ok((
            paths.plugins_dir.clone(),
            names,
            Some(
                "Removes local packages under packages/ and matching ./packages/* entries from settings.json (preserves remote npm:/git: packages and other Pi settings)"
                    .to_string(),
            ),
        ))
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
            if let Some(ref sp) = paths.plugin_config_file {
                for name in &names {
                    unregister_pi_local_package(sp, &format!("./packages/{name}"))?;
                }
            }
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
            stage_pi_plugin(p, stage, opts)
        })
    }
}

fn pi_pkg_entry_matches(item: &Value, spec: &str) -> bool {
    match item {
        Value::String(s) => s.trim() == spec,
        Value::Object(m) => m
            .get("source")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.trim() == spec),
        _ => false,
    }
}

fn register_pi_local_package(settings_path: &std::path::Path, spec: &str) -> Result<(), SyncError> {
    let mut root = read_json_object_or_empty(settings_path)?;
    let arr = root
        .entry("packages".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = arr.as_array_mut() {
        if !list.iter().any(|item| pi_pkg_entry_matches(item, spec)) {
            list.push(Value::String(spec.to_string()));
        }
    }
    write_sorted_json_object(settings_path, root)
}

fn unregister_pi_local_package(
    settings_path: &std::path::Path,
    spec: &str,
) -> Result<(), SyncError> {
    if !settings_path.is_file() {
        return Ok(());
    }
    let mut root = read_json_object_or_empty(settings_path)?;
    let mut changed = false;
    if let Some(list) = root.get_mut("packages").and_then(|v| v.as_array_mut()) {
        let before = list.len();
        list.retain(|item| !pi_pkg_entry_matches(item, spec));
        changed = list.len() != before;
    }
    if changed {
        write_sorted_json_object(settings_path, root)?;
    }
    Ok(())
}

pub fn is_valid_pi_server_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn parse_pi_tool(raw: &str) -> CanonicalTool {
    match raw.trim().to_ascii_lowercase().as_str() {
        "read" => CanonicalTool::Read,
        "write" => CanonicalTool::Write,
        "edit" => CanonicalTool::Edit,
        "bash" => CanonicalTool::Shell,
        "grep" => CanonicalTool::Search,
        "find" => CanonicalTool::Glob,
        "ls" => CanonicalTool::ListDir,
        _ => CanonicalTool::Raw(raw.trim().to_string()),
    }
}

pub fn map_canonical_tool_to_pi(tool: &CanonicalTool) -> Option<&'static str> {
    match tool {
        CanonicalTool::Read => Some("read"),
        CanonicalTool::Write => Some("write"),
        CanonicalTool::Edit => Some("edit"),
        CanonicalTool::Shell => Some("bash"),
        CanonicalTool::Search => Some("grep"),
        CanonicalTool::Glob => Some("find"),
        CanonicalTool::ListDir => Some("ls"),
        _ => None,
    }
}

fn parse_pi_model_tier(model: &str) -> ModelTier {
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

pub fn render_pi_agent_md(agent: &CanonicalAgent) -> Result<(Vec<u8>, Vec<String>), SyncError> {
    let warnings = agent.source_warnings.clone();
    let mut fm = Mapping::new();
    insert_str(&mut fm, "name", &agent.name);
    insert_str(&mut fm, "description", &agent.description);

    if !agent.tools.is_empty() {
        let mut pi_tools = Vec::new();
        for t in &agent.tools {
            if let Some(pt) = map_canonical_tool_to_pi(t) {
                if !pi_tools.contains(&pt) {
                    pi_tools.push(pt);
                }
            }
        }
        if !pi_tools.is_empty() {
            insert_str(&mut fm, "tools", pi_tools.join(", "));
        }
    }

    if let Some(ref raw_m) = agent.raw_model {
        let lower = raw_m.to_ascii_lowercase();
        if lower != "inherit" && !lower.is_empty() {
            insert_str(&mut fm, "model", raw_m);
        }
    }

    let serialized = serialize_markdown(&fm, &agent.body)?;
    Ok((serialized.into_bytes(), warnings))
}

pub fn parse_pi_mcp_entry(name: &str, entry: &Value) -> Result<CanonicalMcpServer, String> {
    let Some(obj) = entry.as_object() else {
        return Err(format!("Pi MCP server '{name}' is not a JSON object"));
    };

    let transport = if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
        let args = obj
            .get("args")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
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
    } else if let Some(url) = obj.get("url").and_then(|v| v.as_str()) {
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
                callback_port: oa
                    .get("callbackPort")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u16::try_from(n).ok()),
                callback_url: oa
                    .get("callbackUrl")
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
            "Pi MCP server '{name}' has neither 'command' nor 'url' (may be a project enable/exposure override)"
        ));
    };

    // Pi `timeout` is already in seconds!
    let timeout_seconds = obj.get("timeout").and_then(|v| v.as_i64());
    let disabled = obj
        .get("enabled")
        .and_then(|v| v.as_bool())
        .map(|en| !en)
        .unwrap_or(false);
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    Ok(CanonicalMcpServer {
        name: name.to_string(),
        transport,
        timeout_seconds,
        disabled,
        enabled_tools: Vec::new(),
        disabled_tools: Vec::new(),
        description,
        source_warnings: Vec::new(),
    })
}

pub fn render_pi_mcp_entry(
    server: &CanonicalMcpServer,
    opts: &AdapterWriteOptions,
) -> Result<(Value, Vec<String>), String> {
    if !is_valid_pi_server_name(&server.name) {
        return Err(format!(
            "MCP server '{}' has characters not allowed by Pi (only letters, digits, '_', and '-' are valid)",
            server.name
        ));
    }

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
            out.insert("url".to_string(), Value::String(url.clone()));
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
                if let Some(port) = oa.callback_port {
                    om.insert("callbackPort".to_string(), Value::Number(port.into()));
                }
                if let Some(ref cb) = oa.callback_url {
                    om.insert("callbackUrl".to_string(), Value::String(cb.clone()));
                }
                if !om.is_empty() {
                    out.insert("oauth".to_string(), Value::Object(om));
                }
            }
        }
        CanonicalMcpTransport::Sse { url, headers } => {
            if !opts.bridge_sse {
                return Err(format!(
                    "MCP server '{}' uses legacy 'sse' transport which Pi rejects (re-run with --bridge-sse to wrap via `npx -y mcp-remote`)",
                    server.name
                ));
            }
            out.insert("command".to_string(), Value::String("npx".to_string()));
            out.insert(
                "args".to_string(),
                Value::Array(
                    sse_bridge_stdio_args(url, headers)
                        .into_iter()
                        .map(Value::String)
                        .collect(),
                ),
            );
            warnings.push(format!(
                "MCP server '{}': bridged legacy 'sse' server via `npx -y mcp-remote`",
                server.name
            ));
        }
        CanonicalMcpTransport::Ws { .. } => {
            return Err(format!(
                "MCP server '{}' uses WebSocket ('ws') transport which is not supported in Pi",
                server.name
            ));
        }
    }

    if let Some(secs) = effective.timeout_seconds {
        if secs > 0 {
            out.insert("timeout".to_string(), Value::Number(secs.into()));
        }
    }
    if effective.disabled {
        out.insert("enabled".to_string(), Value::Bool(false));
    }
    if let Some(ref desc) = effective.description {
        out.insert("description".to_string(), Value::String(desc.clone()));
    }

    let map: Map<String, Value> = out.into_iter().collect();
    Ok((Value::Object(map), warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_mcp_renders_seconds_timeout_enabled_false_and_validates_names() {
        let srv = CanonicalMcpServer {
            name: "my_server-1".to_string(),
            transport: CanonicalMcpTransport::StreamableHttp {
                url: "https://example.com/mcp".to_string(),
                headers: BTreeMap::from([(
                    "Authorization".to_string(),
                    "Bearer ${DOCS_TOKEN}".to_string(),
                )]),
                oauth: None,
                oauth_disabled: false,
            },
            timeout_seconds: Some(90),
            disabled: true,
            enabled_tools: vec![],
            disabled_tools: vec![],
            description: Some("Docs server".to_string()),
            source_warnings: vec![],
        };

        let (val, warnings) = render_pi_mcp_entry(&srv, &AdapterWriteOptions::default()).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(val["url"], "https://example.com/mcp");
        assert_eq!(val["timeout"], 90);
        assert_eq!(val["enabled"], false);
        assert_eq!(val["description"], "Docs server");

        // Invalid name with dots rejected
        let bad = CanonicalMcpServer {
            name: "bad.name".to_string(),
            ..srv
        };
        assert!(render_pi_mcp_entry(&bad, &AdapterWriteOptions::default()).is_err());
    }
}
