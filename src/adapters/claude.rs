use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use serde_yaml::Mapping;
use walkdir::WalkDir;

use crate::adapters::plugins::{
    apply_dir_plugins_sync, extract_manifest_metadata, infer_is_lsp_plugin,
    inspect_dir_plugin_target, load_plugin_contents_from_dir, stage_claude_plugin,
    summarize_plugin_dir, ReadPluginsResult,
};
use crate::adapters::{
    apply_agent_files_sync, apply_json_mcp_map_merge, discover_legacy_commands_as_skills,
    discover_standard_skill_dirs, parse_canonical_skill, read_json_object_or_empty,
    render_standard_skill_md, validate_agent_name, write_sorted_json_object, AdapterReadOptions,
    AdapterWriteOptions, HarnessAdapter, ReadAgentsResult, ReadMcpResult, ReadSkillsResult,
};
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
use crate::paths::{find_project_entry, normalize_path_key, HarnessPaths};
use crate::state::SyncManifest;
use crate::status::{DiagnosticIssue, DiagnosticSeverity};

pub struct ClaudeAdapter;

/// Claude-only subagent frontmatter fields tracked for diagnostic warnings on cross-harness sync.
pub const CLAUDE_ONLY_AGENT_FIELDS: &[&str] = &[
    "hooks",
    "memory",
    "maxTurns",
    "autoCompactWindow",
    "background",
    "effort",
    "isolation",
    "color",
    "initialPrompt",
    "omitClaudeMd",
    "experimental",
];

/// Claude-only skill frontmatter keys that carry behavioral differences worth warning about.
pub const BEHAVIORAL_CLAUDE_SKILL_KEYS: &[&str] = &[
    "context",
    "agent",
    "hooks",
    "disable-model-invocation",
    "user-invocable",
    "allowed-tools",
    "disallowed-tools",
    "paths",
    "shell",
];

impl HarnessAdapter for ClaudeAdapter {
    fn harness(&self) -> Harness {
        Harness::Claude
    }

    fn read_skills(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadSkillsResult, SyncError> {
        let mut res = ReadSkillsResult::default();

        discover_standard_skill_dirs(
            &paths.skills_dir,
            &["synced"],
            &mut res.skills,
            &mut res.warnings,
        )?;

        // Optional claude.ai synced skills under `skills/synced/<bucket>/<skill>/SKILL.md`
        let synced_dir = paths.skills_dir.join("synced");
        if opts.include_synced_skills && synced_dir.is_dir() {
            discover_synced_bucket_skills(&synced_dir, &mut res.skills, &mut res.warnings)?;
        }

        // Optional legacy commands under `commands/**/*.md`
        if opts.include_commands {
            if let Some(ref cmds_dir) = paths.commands_dir {
                discover_legacy_commands_as_skills(cmds_dir, &mut res.skills, &mut res.warnings)?;
            }
        }

        // Attach Claude-specific behavioral warnings to each skill's source_warnings
        for skill in res.skills.values_mut() {
            annotate_claude_skill_warnings(skill);
        }

        Ok(res)
    }

    fn render_skill_md(
        &self,
        skill: &CanonicalSkill,
        opts: &AdapterWriteOptions,
    ) -> Result<(Vec<u8>, Vec<String>), SyncError> {
        render_standard_skill_md(skill, opts.raw_skills, true, true)
    }

    fn read_agents(&self, paths: &HarnessPaths) -> Result<ReadAgentsResult, SyncError> {
        let mut res = ReadAgentsResult::default();
        if !paths.agents_dir.is_dir() {
            return Ok(res);
        }

        let mut md_files: Vec<PathBuf> = WalkDir::new(&paths.agents_dir)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path())
            .filter(|p| {
                p.extension().is_some_and(|ext| ext == "md")
                    && !p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with('.'))
            })
            .collect();
        md_files.sort();

        for file_path in md_files {
            let content =
                fs::read_to_string(&file_path).map_err(|e| SyncError::io(&file_path, e))?;
            let parsed = match parse_markdown(&content) {
                Ok(p) => p,
                Err(e) => {
                    res.warnings.push(format!(
                        "Skipped agent {}: invalid YAML frontmatter ({e})",
                        file_path.display()
                    ));
                    continue;
                }
            };
            let Some(fm) = parsed.frontmatter else {
                res.warnings.push(format!(
                    "Skipped {} (no YAML frontmatter on line 1; treated as documentation)",
                    file_path.display()
                ));
                continue;
            };
            let Some(name) = get_str(&fm, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                res.warnings.push(format!(
                    "Skipped {} (missing required 'name' field; treated as documentation)",
                    file_path.display()
                ));
                continue;
            };
            if let Some(reason) = validate_agent_name(name) {
                res.warnings.push(format!(
                    "Skipped agent '{name}' in {}: {reason}",
                    file_path.display()
                ));
                continue;
            }
            let Some(desc) = get_str(&fm, "description")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                res.warnings.push(format!(
                    "Skipped agent '{name}' in {}: missing required 'description' field",
                    file_path.display()
                ));
                continue;
            };
            if res.agents.contains_key(name) {
                res.warnings.push(format!(
                    "Duplicate agent name '{name}' in {}; keeping first definition",
                    file_path.display()
                ));
                continue;
            }

            let agent = parse_claude_agent_frontmatter(name, desc, &fm, parsed.body);
            res.agents.insert(name.to_string(), agent);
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
            |agent| render_claude_agent(agent, opts),
        )
    }

    fn read_mcp(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadMcpResult, SyncError> {
        let mut res = ReadMcpResult::default();
        let mut disabled_set: HashSet<String> = HashSet::new();

        // Load disabledMcpjsonServers from Claude settings files
        for settings_path in &paths.settings_files {
            if !settings_path.is_file() {
                continue;
            }
            match read_json_object_or_empty(settings_path) {
                Ok(map) => {
                    if let Some(arr) = map.get("disabledMcpjsonServers").and_then(|v| v.as_array())
                    {
                        for item in arr {
                            if let Some(n) = item.as_str() {
                                disabled_set.insert(n.to_string());
                            }
                        }
                    }
                }
                Err(e) => {
                    res.warnings.push(format!(
                        "Could not read settings {}: {e}",
                        settings_path.display()
                    ));
                }
            }
        }

        let claude_json_val: Option<Value> = match &paths.claude_json {
            Some(p) if p.is_file() => {
                let raw = fs::read_to_string(p).map_err(|e| SyncError::io(p, e))?;
                let val: Value =
                    serde_json::from_str(&raw).map_err(|e| SyncError::json_parse(p, e))?;
                Some(val)
            }
            _ => None,
        };

        let mut raw_servers: BTreeMap<String, Value> = BTreeMap::new();

        if paths.is_global {
            if let Some(ref cj) = claude_json_val {
                if let Some(servers) = cj.get("mcpServers").and_then(|v| v.as_object()) {
                    for (name, cfg) in servers {
                        raw_servers.insert(name.clone(), cfg.clone());
                    }
                }
                if let (Some(projects), Some(ref local_key)) = (
                    cj.get("projects").and_then(|v| v.as_object()),
                    &paths.local_project_key,
                ) {
                    if let Some((_k, proj_val)) = find_project_entry(projects, local_key) {
                        collect_disabled_from_proj(proj_val, &mut disabled_set);
                        if let Some(home_servers) =
                            proj_val.get("mcpServers").and_then(|v| v.as_object())
                        {
                            res.home_local_count = home_servers.len();
                            if opts.include_local_mcp && !home_servers.is_empty() {
                                res.used_local_scope = true;
                                for (name, cfg) in home_servers {
                                    raw_servers.insert(name.clone(), cfg.clone());
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // Project `.mcp.json`
            if paths.mcp_file.is_file() {
                let map = read_json_object_or_empty(&paths.mcp_file)?;
                if let Some(servers) = map.get("mcpServers").and_then(|v| v.as_object()) {
                    for (name, cfg) in servers {
                        raw_servers.insert(name.clone(), cfg.clone());
                    }
                }
            }
            // Local `~/.claude.json -> projects[<project>].mcpServers` (overrides project)
            if let (Some(ref cj), Some(ref local_key)) =
                (&claude_json_val, &paths.local_project_key)
            {
                if let Some(projects) = cj.get("projects").and_then(|v| v.as_object()) {
                    if let Some((_k, proj_val)) = find_project_entry(projects, local_key) {
                        collect_disabled_from_proj(proj_val, &mut disabled_set);
                        if opts.include_local_mcp {
                            if let Some(local_servers) =
                                proj_val.get("mcpServers").and_then(|v| v.as_object())
                            {
                                if !local_servers.is_empty() {
                                    res.used_local_scope = true;
                                    for (name, cfg) in local_servers {
                                        raw_servers.insert(name.clone(), cfg.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        for (name, raw_cfg) in raw_servers {
            let is_disabled = disabled_set.contains(&name);
            match parse_claude_mcp_entry(&name, &raw_cfg, is_disabled) {
                Ok(srv) => {
                    res.servers.insert(name, srv);
                }
                Err(skip_reason) => {
                    res.warnings.push(skip_reason);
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
        let write_to_local_projects = !paths.is_global && paths.scope_label == "local";

        if write_to_local_projects {
            let cj_path = paths.claude_json.as_deref().unwrap_or(&paths.mcp_file);
            let mut root = read_json_object_or_empty(cj_path)?;
            let proj_key = paths
                .local_project_key
                .as_deref()
                .map(normalize_path_key)
                .unwrap_or_else(|| ".".to_string());

            let projects_val = root
                .entry("projects".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            let projects_map = projects_val.as_object_mut().ok_or_else(|| {
                SyncError::InvalidArgument(format!(
                    "'projects' in {} must be a JSON object",
                    cj_path.display()
                ))
            })?;
            let proj_entry = projects_map
                .entry(proj_key)
                .or_insert_with(|| Value::Object(Map::new()));
            let proj_obj = proj_entry.as_object_mut().ok_or_else(|| {
                SyncError::InvalidArgument(format!(
                    "project entry in {} is not an object",
                    cj_path.display()
                ))
            })?;

            let existing_val = proj_obj
                .remove("mcpServers")
                .unwrap_or_else(|| Value::Object(Map::new()));
            let mut target_servers: BTreeMap<String, Value> = match existing_val {
                Value::Object(m) => m.into_iter().collect(),
                _ => BTreeMap::new(),
            };

            let (report, dirty) = apply_json_mcp_map_merge(
                servers,
                &mut target_servers,
                cj_path,
                manifest,
                opts,
                |srv| Ok(render_claude_mcp_entry(srv, opts)),
            )?;

            if dirty && !opts.dry_run {
                let servers_map: Map<String, Value> = target_servers.into_iter().collect();
                proj_obj.insert("mcpServers".to_string(), Value::Object(servers_map));
                write_sorted_json_object(cj_path, root)?;
            }
            return Ok(report);
        }

        // Global (`~/.claude.json` top-level `mcpServers`) OR Project (`<project>/.mcp.json`)
        let target_path = if paths.is_global {
            paths.claude_json.as_deref().unwrap_or(&paths.mcp_file)
        } else {
            &paths.mcp_file
        };
        let mut root = read_json_object_or_empty(target_path)?;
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
            target_path,
            manifest,
            opts,
            |srv| Ok(render_claude_mcp_entry(srv, opts)),
        )?;

        if dirty && !opts.dry_run {
            let servers_map: Map<String, Value> = target_servers.into_iter().collect();
            root.insert("mcpServers".to_string(), Value::Object(servers_map));
            write_sorted_json_object(target_path, root)?;
        }

        Ok(report)
    }

    fn list_target_agent_names(&self, paths: &HarnessPaths) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        if !paths.agents_dir.is_dir() {
            return set;
        }
        for entry in WalkDir::new(&paths.agents_dir)
            .follow_links(true)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
        {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "md") {
                if let Ok(text) = fs::read_to_string(p) {
                    if let Ok(parsed) = parse_markdown(&text) {
                        if let Some(name) = parsed
                            .frontmatter
                            .as_ref()
                            .and_then(|fm| get_str(fm, "name"))
                        {
                            set.insert(name.trim().to_string());
                        }
                    }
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
        let (bytes, _) = render_claude_agent(agent, opts)?;
        Ok((paths.agents_dir.join(format!("{}.md", agent.name)), bytes))
    }

    fn read_target_mcp_hashes(
        &self,
        paths: &HarnessPaths,
    ) -> Result<BTreeMap<String, String>, SyncError> {
        let mut out = BTreeMap::new();
        if !paths.is_global && paths.scope_label == "local" {
            let cj_path = paths.claude_json.as_deref().unwrap_or(&paths.mcp_file);
            if !cj_path.is_file() {
                return Ok(out);
            }
            let root = read_json_object_or_empty(cj_path)?;
            if let (Some(projects), Some(ref local_key)) = (
                root.get("projects").and_then(|v| v.as_object()),
                &paths.local_project_key,
            ) {
                if let Some((_k, proj_val)) = find_project_entry(projects, local_key) {
                    if let Some(servers) = proj_val.get("mcpServers").and_then(|v| v.as_object()) {
                        for (k, v) in servers {
                            out.insert(k.clone(), hash_bytes(&serde_json::to_vec(v)?));
                        }
                    }
                }
            }
            return Ok(out);
        }

        let target_path = if paths.is_global {
            paths.claude_json.as_deref().unwrap_or(&paths.mcp_file)
        } else {
            &paths.mcp_file
        };
        if !target_path.is_file() {
            return Ok(out);
        }
        let root = read_json_object_or_empty(target_path)?;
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
        match render_claude_mcp_entry(server, opts) {
            Ok((val, _)) => Ok(Some(hash_bytes(&serde_json::to_vec(&val)?))),
            Err(_) => Ok(None),
        }
    }

    fn doctor_validate(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
        issues: &mut Vec<DiagnosticIssue>,
    ) -> Result<(), SyncError> {
        let scope = paths.scope_label.clone();

        // Validate skills
        if paths.skills_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&paths.skills_dir) {
                let mut entries: Vec<PathBuf> =
                    rd.filter_map(|e| e.ok().map(|de| de.path())).collect();
                entries.sort();
                for entry in entries {
                    let Some(name) = entry
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                    else {
                        continue;
                    };
                    if name.starts_with('.') || name.eq_ignore_ascii_case("synced") {
                        continue;
                    }
                    let Ok(meta) = fs::metadata(&entry) else {
                        issues.push(DiagnosticIssue {
                            scope: scope.clone(),
                            category: "skills".to_string(),
                            severity: DiagnosticSeverity::Error,
                            path: Some(entry),
                            message: format!("Skill '{name}' is a broken symlink"),
                        });
                        continue;
                    };
                    if !meta.is_dir() {
                        continue;
                    }
                    let skill_md = entry.join("SKILL.md");
                    if !skill_md.is_file() {
                        issues.push(DiagnosticIssue {
                            scope: scope.clone(),
                            category: "skills".to_string(),
                            severity: DiagnosticSeverity::Warning,
                            path: Some(entry),
                            message: format!("Skill folder '{name}' is missing SKILL.md"),
                        });
                        continue;
                    }
                    match fs::read_to_string(&skill_md) {
                        Err(e) => issues.push(DiagnosticIssue {
                            scope: scope.clone(),
                            category: "skills".to_string(),
                            severity: DiagnosticSeverity::Error,
                            path: Some(skill_md),
                            message: format!("Cannot read SKILL.md: {e}"),
                        }),
                        Ok(content) => match parse_markdown(&content) {
                            Err(e) => issues.push(DiagnosticIssue {
                                scope: scope.clone(),
                                category: "skills".to_string(),
                                severity: DiagnosticSeverity::Error,
                                path: Some(skill_md),
                                message: format!("Invalid YAML frontmatter: {e}"),
                            }),
                            Ok(parsed) => {
                                let has_desc = parsed
                                    .frontmatter
                                    .as_ref()
                                    .and_then(|fm| get_str(fm, "description"))
                                    .is_some_and(|s| !s.trim().is_empty());
                                if !has_desc {
                                    issues.push(DiagnosticIssue {
                                        scope: scope.clone(),
                                        category: "skills".to_string(),
                                        severity: DiagnosticSeverity::Warning,
                                        path: Some(skill_md),
                                        message: format!(
                                            "Skill '{name}' omits 'description' frontmatter (will be synthesized on sync)"
                                        ),
                                    });
                                }
                            }
                        },
                    }
                }
            }
        }

        // Validate agents
        if paths.agents_dir.is_dir() {
            let mut seen_names: BTreeSet<String> = BTreeSet::new();
            let mut files: Vec<PathBuf> = WalkDir::new(&paths.agents_dir)
                .follow_links(true)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
                .map(|e| e.into_path())
                .filter(|p| p.extension().is_some_and(|ext| ext == "md"))
                .collect();
            files.sort();
            for file_path in files {
                let Ok(content) = fs::read_to_string(&file_path) else {
                    issues.push(DiagnosticIssue {
                        scope: scope.clone(),
                        category: "agents".to_string(),
                        severity: DiagnosticSeverity::Error,
                        path: Some(file_path),
                        message: "Cannot read agent file".to_string(),
                    });
                    continue;
                };
                match parse_markdown(&content) {
                    Err(e) => issues.push(DiagnosticIssue {
                        scope: scope.clone(),
                        category: "agents".to_string(),
                        severity: DiagnosticSeverity::Error,
                        path: Some(file_path),
                        message: format!("Invalid YAML frontmatter: {e}"),
                    }),
                    Ok(parsed) => {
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
                            issues.push(DiagnosticIssue {
                                scope: scope.clone(),
                                category: "agents".to_string(),
                                severity: DiagnosticSeverity::Error,
                                path: Some(file_path.clone()),
                                message: format!("Invalid agent name '{name}': {reason}"),
                            });
                            continue;
                        }
                        if get_str(&fm, "description")
                            .map(str::trim)
                            .is_none_or(|s| s.is_empty())
                        {
                            issues.push(DiagnosticIssue {
                                scope: scope.clone(),
                                category: "agents".to_string(),
                                severity: DiagnosticSeverity::Error,
                                path: Some(file_path.clone()),
                                message: format!(
                                    "Agent '{name}' has 'name' but is missing required 'description'"
                                ),
                            });
                        }
                        if !seen_names.insert(name.to_string()) {
                            issues.push(DiagnosticIssue {
                                scope: scope.clone(),
                                category: "agents".to_string(),
                                severity: DiagnosticSeverity::Warning,
                                path: Some(file_path),
                                message: format!(
                                    "Duplicate agent name '{name}' across subdirectories"
                                ),
                            });
                        }
                    }
                }
            }
        }

        // Validate MCP JSON files
        if let Some(ref cj) = paths.claude_json {
            if cj.is_file() {
                if let Err(e) = read_json_object_or_empty(cj) {
                    issues.push(DiagnosticIssue {
                        scope: scope.clone(),
                        category: "mcp".to_string(),
                        severity: DiagnosticSeverity::Error,
                        path: Some(cj.clone()),
                        message: e.to_string(),
                    });
                }
            }
        }
        if !paths.is_global && paths.mcp_file.is_file() {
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
        if let Some(ref reg_path) = paths.plugin_registry_file {
            if reg_path.is_file() {
                if let Err(e) = read_json_object_or_empty(reg_path) {
                    issues.push(DiagnosticIssue {
                        scope: scope.clone(),
                        category: "plugins".to_string(),
                        severity: DiagnosticSeverity::Error,
                        path: Some(reg_path.clone()),
                        message: e.to_string(),
                    });
                }
            }
        }
        if let Ok(loaded) = self.read_mcp(paths, opts) {
            for w in loaded.warnings {
                issues.push(DiagnosticIssue {
                    scope: scope.clone(),
                    category: "mcp".to_string(),
                    severity: DiagnosticSeverity::Warning,
                    path: None,
                    message: w,
                });
            }
        }

        Ok(())
    }

    fn list_cleanable_mcp_servers(
        &self,
        paths: &HarnessPaths,
    ) -> Result<(PathBuf, Vec<String>, Option<String>), SyncError> {
        let write_to_local_projects = !paths.is_global && paths.scope_label == "local";
        if write_to_local_projects {
            let cj_path = paths.claude_json.as_deref().unwrap_or(&paths.mcp_file);
            let mut names = Vec::new();
            if cj_path.is_file() {
                let root = read_json_object_or_empty(cj_path)?;
                if let (Some(projects), Some(ref local_key)) = (
                    root.get("projects").and_then(|v| v.as_object()),
                    &paths.local_project_key,
                ) {
                    if let Some((_k, proj_val)) = find_project_entry(projects, local_key) {
                        if let Some(servers) =
                            proj_val.get("mcpServers").and_then(|v| v.as_object())
                        {
                            names.extend(servers.keys().cloned());
                        }
                    }
                }
            }
            names.sort();
            return Ok((
                cj_path.to_path_buf(),
                names,
                Some(
                    "Clears only projects[<project>].mcpServers in ~/.claude.json (preserves account, history, and other projects)"
                        .to_string(),
                ),
            ));
        }

        let target_path = if paths.is_global {
            paths.claude_json.as_deref().unwrap_or(&paths.mcp_file)
        } else {
            &paths.mcp_file
        };
        let mut names = Vec::new();
        if target_path.is_file() {
            let root = read_json_object_or_empty(target_path)?;
            if let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) {
                names.extend(servers.keys().cloned());
            }
        }
        names.sort();
        let note = if paths.is_global {
            Some(
                "Clears only top-level mcpServers in ~/.claude.json (preserves account, history, and projects)"
                    .to_string(),
            )
        } else {
            None
        };
        Ok((target_path.to_path_buf(), names, note))
    }

    fn clear_all_mcp_servers(
        &self,
        paths: &HarnessPaths,
        dry_run: bool,
    ) -> Result<Vec<String>, SyncError> {
        let write_to_local_projects = !paths.is_global && paths.scope_label == "local";
        if write_to_local_projects {
            let cj_path = paths.claude_json.as_deref().unwrap_or(&paths.mcp_file);
            if !cj_path.is_file() {
                return Ok(Vec::new());
            }
            let mut root = read_json_object_or_empty(cj_path)?;
            let matched_key = match (
                root.get("projects").and_then(|v| v.as_object()),
                &paths.local_project_key,
            ) {
                (Some(projects), Some(local_key)) => {
                    find_project_entry(projects, local_key).map(|(k, _)| k.to_string())
                }
                _ => None,
            };
            let Some(proj_key) = matched_key else {
                return Ok(Vec::new());
            };
            let mut removed = Vec::new();
            if let Some(proj_obj) = root
                .get_mut("projects")
                .and_then(|v| v.as_object_mut())
                .and_then(|m| m.get_mut(&proj_key))
                .and_then(|v| v.as_object_mut())
            {
                if let Some(servers) = proj_obj.get("mcpServers").and_then(|v| v.as_object()) {
                    removed.extend(servers.keys().cloned());
                }
                removed.sort();
                if !dry_run && !removed.is_empty() {
                    proj_obj.insert("mcpServers".to_string(), Value::Object(Map::new()));
                }
            }
            if !dry_run && !removed.is_empty() {
                write_sorted_json_object(cj_path, root)?;
            }
            return Ok(removed);
        }

        let target_path = if paths.is_global {
            paths.claude_json.as_deref().unwrap_or(&paths.mcp_file)
        } else {
            &paths.mcp_file
        };
        if !target_path.is_file() {
            return Ok(Vec::new());
        }
        let mut root = read_json_object_or_empty(target_path)?;
        let mut removed: Vec<String> = root
            .get("mcpServers")
            .and_then(|v| v.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        removed.sort();
        if !dry_run && !removed.is_empty() {
            root.insert("mcpServers".to_string(), Value::Object(Map::new()));
            write_sorted_json_object(target_path, root)?;
        }
        Ok(removed)
    }

    fn read_plugins(
        &self,
        paths: &HarnessPaths,
        opts: &AdapterReadOptions,
    ) -> Result<ReadPluginsResult, SyncError> {
        let mut res = ReadPluginsResult::default();

        // Load `enabledPlugins` from settings files (later files override earlier, e.g. settings.local.json)
        let mut enabled_map: BTreeMap<String, bool> = BTreeMap::new();
        for sp in &paths.settings_files {
            if sp.is_file() {
                if let Ok(settings) = read_json_object_or_empty(sp) {
                    if let Some(ep) = settings.get("enabledPlugins").and_then(|v| v.as_object()) {
                        for (k, v) in ep {
                            if let Some(b) = v.as_bool() {
                                enabled_map.insert(k.clone(), b);
                            }
                        }
                    }
                }
            }
        }

        let plugins_map: Map<String, Value> = match paths.plugin_registry_file.as_deref() {
            Some(reg_path) if reg_path.is_file() => read_json_object_or_empty(reg_path)?
                .get("plugins")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default(),
            _ => Map::new(),
        };

        let mut marketplace_cache: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut loaded_keys: BTreeSet<String> = BTreeSet::new();

        // Pass 1: Plugins explicitly registered for this scope in `installed_plugins.json`
        for (plugin_key, records_val) in &plugins_map {
            let Some(records) = records_val.as_array() else {
                continue;
            };
            let Some(record) = select_claude_plugin_record_for_scope(records, paths) else {
                continue;
            };
            loaded_keys.insert(plugin_key.clone());

            let enabled = enabled_map.get(plugin_key).copied().unwrap_or(true);
            if !enabled && !opts.include_disabled_plugins {
                res.warnings.push(format!(
                    "Skipped disabled Claude plugin '{plugin_key}' (pass --include-disabled-plugins to include)"
                ));
                continue;
            }

            let Some(install_path_str) = record.get("installPath").and_then(|v| v.as_str()) else {
                continue;
            };
            let install_path = PathBuf::from(install_path_str);
            if !install_path.is_dir() {
                res.warnings.push(format!(
                    "Skipped Claude plugin '{plugin_key}': installPath {} does not exist",
                    install_path.display()
                ));
                continue;
            }

            let (short_name, marketplace) = split_plugin_key(plugin_key);
            let record_version = record
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("1.0.0");

            load_claude_plugin_from_dir(
                &short_name,
                marketplace,
                record_version,
                enabled,
                &install_path,
                paths,
                opts,
                &mut marketplace_cache,
                &mut res,
            )?;
        }

        // Pass 2 & 3 (non-global scopes): project plugins enabled via `.claude/settings(.local).json`
        // (even without a projectPath record in installed_plugins.json) or unpacked in `.claude/plugins/`.
        if !paths.is_global {
            for (plugin_key, &enabled) in &enabled_map {
                if loaded_keys.contains(plugin_key) {
                    continue;
                }
                if !enabled && !opts.include_disabled_plugins {
                    res.warnings.push(format!(
                        "Skipped disabled Claude plugin '{plugin_key}' (pass --include-disabled-plugins to include)"
                    ));
                    continue;
                }

                let (short_name, marketplace) = split_plugin_key(plugin_key);
                if let Some((install_path, resolved_version)) = resolve_claude_enabled_plugin_dir(
                    plugin_key,
                    &short_name,
                    marketplace.as_deref(),
                    paths,
                    &plugins_map,
                    &mut marketplace_cache,
                ) {
                    load_claude_plugin_from_dir(
                        &short_name,
                        marketplace,
                        resolved_version.as_deref().unwrap_or("1.0.0"),
                        enabled,
                        &install_path,
                        paths,
                        opts,
                        &mut marketplace_cache,
                        &mut res,
                    )?;
                } else if enabled {
                    res.warnings.push(format!(
                        "Project-enabled Claude plugin '{plugin_key}' was not found in local workspace, marketplaces, or plugin cache"
                    ));
                }
            }

            if let Some(ref ws) = paths.workspace_root {
                let local_plugins_dir = ws.join(".claude").join("plugins");
                if local_plugins_dir.is_dir() {
                    if let Ok(rd) = fs::read_dir(&local_plugins_dir) {
                        let mut entries: Vec<PathBuf> =
                            rd.filter_map(|e| e.ok().map(|de| de.path())).collect();
                        entries.sort();
                        for entry in entries {
                            let Some(dir_name) = entry.file_name().and_then(|n| n.to_str()) else {
                                continue;
                            };
                            if dir_name.starts_with('.')
                                || matches!(dir_name, "cache" | "marketplaces")
                                || !fs::metadata(&entry).is_ok_and(|m| m.is_dir())
                            {
                                continue;
                            }
                            let has_manifest = entry.join(".claude-plugin/plugin.json").is_file()
                                || entry.join("plugin.json").is_file();
                            if !has_manifest {
                                continue;
                            }
                            let enabled = enabled_map.get(dir_name).copied().unwrap_or(true);
                            if !enabled && !opts.include_disabled_plugins {
                                res.warnings.push(format!(
                                    "Skipped disabled Claude plugin '{dir_name}' (pass --include-disabled-plugins to include)"
                                ));
                                continue;
                            }
                            load_claude_plugin_from_dir(
                                dir_name,
                                None,
                                "1.0.0",
                                enabled,
                                &entry,
                                paths,
                                opts,
                                &mut marketplace_cache,
                                &mut res,
                            )?;
                        }
                    }
                }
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
        let cache_root = dst_paths.plugins_dir.clone();
        let reg_path = dst_paths.plugin_registry_file.clone();
        let settings_path = dst_paths.plugin_config_file.clone();
        let scope_name = if dst_paths.is_global {
            "user".to_string()
        } else if dst_paths.scope_label == "local" {
            "local".to_string()
        } else {
            "project".to_string()
        };
        let proj_path = dst_paths.workspace_root.clone();

        apply_dir_plugins_sync(
            plugins,
            Harness::Claude,
            &existing_names,
            manifest,
            opts,
            |plugin| {
                let target_dir = cache_root
                    .join("harness-sync")
                    .join(&plugin.name)
                    .join(&plugin.version);
                (target_dir, Some(format!("{}@harness-sync", plugin.name)))
            },
            |plugin, stage_dir| stage_claude_plugin(plugin, stage_dir, opts),
            |plugin, target_dir| {
                let key = format!("{}@harness-sync", plugin.name);
                if let Some(ref rp) = reg_path {
                    upsert_claude_installed_plugin(
                        rp,
                        &key,
                        &scope_name,
                        proj_path.as_deref(),
                        target_dir,
                        &plugin.version,
                    )?;
                }
                if let Some(ref sp) = settings_path {
                    set_claude_plugin_enabled_in_settings(sp, &key, Some(true))?;
                }
                Ok(())
            },
            |name, managed| {
                let key = managed
                    .registry_key
                    .clone()
                    .unwrap_or_else(|| format!("{name}@harness-sync"));
                let mut removed_paths = Vec::new();
                if let Some(ref rp) = reg_path {
                    removed_paths = remove_claude_installed_plugin_for_scope(
                        rp,
                        &key,
                        &scope_name,
                        proj_path.as_deref(),
                    )?;
                }
                if let Some(ref sp) = settings_path {
                    set_claude_plugin_enabled_in_settings(sp, &key, None)?;
                }
                for p in removed_paths {
                    if p.exists() {
                        let _ = fs::remove_dir_all(&p);
                    }
                }
                Ok(())
            },
        )
    }

    fn list_target_plugin_names(&self, paths: &HarnessPaths) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        let Some(ref reg_path) = paths.plugin_registry_file else {
            return set;
        };
        let Ok(reg) = read_json_object_or_empty(reg_path) else {
            return set;
        };
        let Some(plugins_map) = reg.get("plugins").and_then(|v| v.as_object()) else {
            return set;
        };
        for (key, records_val) in plugins_map {
            if let Some(records) = records_val.as_array() {
                if select_claude_plugin_record_for_scope(records, paths).is_some() {
                    let short = key.split_once('@').map_or(key.as_str(), |(n, _)| n);
                    set.insert(short.to_string());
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
        let mut names = Vec::new();
        let display_path = paths
            .plugin_registry_file
            .clone()
            .unwrap_or_else(|| paths.plugins_dir.clone());
        if let Some(ref reg_path) = paths.plugin_registry_file {
            if reg_path.is_file() {
                let reg = read_json_object_or_empty(reg_path)?;
                if let Some(plugins_map) = reg.get("plugins").and_then(|v| v.as_object()) {
                    for (key, records_val) in plugins_map {
                        if let Some(records) = records_val.as_array() {
                            if records.iter().any(|r| {
                                claude_record_matches_exact_scope(
                                    r,
                                    paths.is_global,
                                    &paths.scope_label,
                                    paths.workspace_root.as_deref(),
                                )
                            }) {
                                names.push(key.clone());
                            }
                        }
                    }
                }
            }
        }
        names.sort();
        Ok((
            display_path,
            names,
            Some(
                "Removes only matching-scope plugin records from installed_plugins.json and enabledPlugins in settings.json (preserves other scopes, shared cache dirs still referenced by another scope, and all other Claude settings)"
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
        let (_disp, listed, _note) = self.list_cleanable_plugins(paths, false)?;
        if dry_run || listed.is_empty() {
            return Ok(listed);
        }

        let scope_name = if paths.is_global {
            "user"
        } else if paths.scope_label == "local" {
            "local"
        } else {
            "project"
        };

        if let Some(ref reg_path) = paths.plugin_registry_file {
            for key in &listed {
                let orphaned_paths = remove_claude_installed_plugin_for_scope(
                    reg_path,
                    key,
                    scope_name,
                    paths.workspace_root.as_deref(),
                )?;
                for p in orphaned_paths {
                    if p.exists() {
                        let _ = fs::remove_dir_all(&p);
                    }
                }
            }
        }
        if let Some(ref sp) = paths.plugin_config_file {
            for key in &listed {
                set_claude_plugin_enabled_in_settings(sp, key, None)?;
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
        let primary_dir = dst_paths
            .plugins_dir
            .join("harness-sync")
            .join(&plugin.name)
            .join(&plugin.version);

        let mut cross_source = None;
        if let Some(ref reg_path) = dst_paths.plugin_registry_file {
            if let Ok(reg) = read_json_object_or_empty(reg_path) {
                if let Some(plugins_map) = reg.get("plugins").and_then(|v| v.as_object()) {
                    for (key, records_val) in plugins_map {
                        let short = key.split_once('@').map_or(key.as_str(), |(n, _)| n);
                        if short != plugin.name {
                            continue;
                        }
                        if let Some(records) = records_val.as_array() {
                            if let Some(rec) =
                                select_claude_plugin_record_for_scope(records, dst_paths)
                            {
                                let ver = rec
                                    .get("version")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("1.0.0");
                                let inst_path = rec
                                    .get("installPath")
                                    .and_then(|v| v.as_str())
                                    .map(PathBuf::from);
                                let sum = match inst_path.as_deref() {
                                    Some(p) if p.is_dir() => {
                                        format!("{key} ({})", summarize_plugin_dir(p))
                                    }
                                    _ => format!("registered as {key} (v{ver})"),
                                };
                                cross_source =
                                    Some((inst_path.unwrap_or_else(|| reg_path.clone()), sum));
                                break;
                            }
                        }
                    }
                }
            }
        }

        inspect_dir_plugin_target(plugin, &primary_dir, cross_source, |p, stage| {
            stage_claude_plugin(p, stage, opts)
        })
    }
}

fn lookup_claude_marketplace_plugin(
    marketplaces_dir: Option<&Path>,
    marketplace: Option<&str>,
    short_name: &str,
    cache: &mut BTreeMap<String, Vec<Value>>,
) -> (Option<String>, Vec<String>, bool) {
    let (Some(mp_dir), Some(mp_name)) = (marketplaces_dir, marketplace) else {
        return (None, Vec::new(), false);
    };
    if !cache.contains_key(mp_name) {
        let mp_json = mp_dir
            .join(mp_name)
            .join(".claude-plugin")
            .join("marketplace.json");
        let list = read_json_object_or_empty(&mp_json)
            .ok()
            .and_then(|obj| obj.get("plugins").and_then(|v| v.as_array()).cloned())
            .unwrap_or_default();
        cache.insert(mp_name.to_string(), list);
    }
    let Some(entries) = cache.get(mp_name) else {
        return (None, Vec::new(), false);
    };
    let Some(entry) = entries
        .iter()
        .find(|e| e.get("name").and_then(|v| v.as_str()) == Some(short_name))
    else {
        return (None, Vec::new(), false);
    };

    let desc = entry
        .get("description")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut lsp_servers = Vec::new();
    let mut has_lsp = false;
    match entry.get("lspServers") {
        Some(Value::Object(m)) => {
            has_lsp = true;
            lsp_servers.extend(m.keys().cloned());
        }
        Some(Value::String(s)) if !s.trim().is_empty() => {
            has_lsp = true;
        }
        _ => {}
    }
    (desc, lsp_servers, has_lsp)
}

fn split_plugin_key(plugin_key: &str) -> (String, Option<String>) {
    match plugin_key.split_once('@') {
        Some((n, mp)) => (n.to_string(), Some(mp.to_string())),
        None => (plugin_key.to_string(), None),
    }
}

#[allow(clippy::too_many_arguments)]
fn load_claude_plugin_from_dir(
    short_name: &str,
    marketplace: Option<String>,
    record_version: &str,
    enabled: bool,
    install_path: &Path,
    paths: &HarnessPaths,
    opts: &AdapterReadOptions,
    marketplace_cache: &mut BTreeMap<String, Vec<Value>>,
    res: &mut ReadPluginsResult,
) -> Result<(), SyncError> {
    let manifest_path = [
        install_path.join(".claude-plugin").join("plugin.json"),
        install_path.join("plugin.json"),
    ]
    .into_iter()
    .find(|p| p.is_file());
    let manifest_obj = manifest_path
        .as_deref()
        .and_then(|p| read_json_object_or_empty(p).ok());

    let (name, version, mut description, author, homepage, repository, license, keywords) =
        extract_manifest_metadata(manifest_obj.as_ref(), short_name, record_version);
    if res.plugins.contains_key(&name) {
        return Ok(());
    }

    let mut contents =
        load_plugin_contents_from_dir(install_path, manifest_obj.as_ref(), opts.include_commands)?;
    res.warnings.extend(contents.warnings.clone());

    // Enrich from local marketplace.json (handles `strict: false` plugins e.g. language server plugins)
    let (mp_desc, mp_lsp_servers, mp_has_lsp) = lookup_claude_marketplace_plugin(
        paths.plugin_marketplaces_dir.as_deref(),
        marketplace.as_deref(),
        short_name,
        marketplace_cache,
    );
    if description.is_none() {
        description = mp_desc;
    }
    if !mp_lsp_servers.is_empty() {
        let mut merged: BTreeSet<String> = contents.lsp_servers.iter().cloned().collect();
        merged.extend(mp_lsp_servers);
        contents.lsp_servers = merged.into_iter().collect();
    }
    if mp_has_lsp {
        contents.is_lsp_plugin = true;
    }
    let is_lsp_plugin = infer_is_lsp_plugin(&name, description.as_deref(), install_path, &contents);

    res.plugins.insert(
        name.clone(),
        CanonicalPlugin {
            name,
            marketplace,
            version,
            description,
            author,
            homepage,
            repository,
            license,
            keywords,
            enabled,
            source_dir: install_path.to_path_buf(),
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
    Ok(())
}

fn resolve_marketplace_relative_dir(base_dir: &Path, raw_source: &str) -> Option<PathBuf> {
    let trimmed = raw_source.trim();
    if trimmed.is_empty() || trimmed.contains("..") {
        return None;
    }
    let candidate = if trimmed == "." || trimmed == "./" {
        base_dir.to_path_buf()
    } else {
        base_dir.join(trimmed.trim_start_matches("./"))
    };
    candidate.is_dir().then_some(candidate)
}

fn find_plugin_dir_in_marketplace_manifest(
    mp_root: &Path,
    short_name: &str,
) -> Option<(PathBuf, Option<String>)> {
    let mp_json = mp_root.join(".claude-plugin").join("marketplace.json");
    if !mp_json.is_file() {
        return None;
    }
    let root = read_json_object_or_empty(&mp_json).ok()?;
    let entries = root.get("plugins").and_then(|v| v.as_array())?;
    for entry in entries {
        if entry.get("name").and_then(|v| v.as_str()) != Some(short_name) {
            continue;
        }
        let ver = entry
            .get("version")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(src_str) = entry.get("source").and_then(|v| v.as_str()) {
            if let Some(dir) = resolve_marketplace_relative_dir(mp_root, src_str) {
                return Some((dir, ver));
            }
        }
    }
    None
}

fn resolve_claude_enabled_plugin_dir(
    plugin_key: &str,
    short_name: &str,
    marketplace: Option<&str>,
    paths: &HarnessPaths,
    plugins_map: &Map<String, Value>,
    _marketplace_cache: &mut BTreeMap<String, Vec<Value>>,
) -> Option<(PathBuf, Option<String>)> {
    // 1. Workspace `.claude-plugin/marketplace.json` or `.claude-plugin/plugin.json`
    if let Some(ref ws) = paths.workspace_root {
        if let Some(found) = find_plugin_dir_in_marketplace_manifest(ws, short_name) {
            return Some(found);
        }
        let ws_manifest = ws.join(".claude-plugin").join("plugin.json");
        if ws_manifest.is_file() {
            if let Ok(obj) = read_json_object_or_empty(&ws_manifest) {
                if obj.get("name").and_then(|v| v.as_str()) == Some(short_name) {
                    let ver = obj
                        .get("version")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    return Some((ws.clone(), ver));
                }
            }
        }
    }

    // 2. Existing records for `plugin_key` in `installed_plugins.json` (across local/project/user)
    if let Some(records) = plugins_map.get(plugin_key).and_then(|v| v.as_array()) {
        let mut best: Option<(u8, PathBuf, Option<String>)> = None;
        for rec in records {
            let Some(ip_str) = rec.get("installPath").and_then(|v| v.as_str()) else {
                continue;
            };
            let ip = PathBuf::from(ip_str);
            if !ip.is_dir() {
                continue;
            }
            let sc = rec.get("scope").and_then(|v| v.as_str()).unwrap_or("");
            let matches_ws = paths
                .workspace_root
                .as_deref()
                .zip(rec.get("projectPath").and_then(|v| v.as_str()))
                .is_some_and(|(ws, pp)| is_same_path(Path::new(pp), ws));
            let rank = match (matches_ws, sc) {
                (true, "local") => 0,
                (true, "project") => 1,
                (false, "local") | (false, "project") => 2,
                (_, "user") => 3,
                _ => 4,
            };
            let ver = rec
                .get("version")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if best.as_ref().is_none_or(|(b_rank, _, _)| rank < *b_rank) {
                best = Some((rank, ip, ver));
            }
        }
        if let Some((_, ip, ver)) = best {
            return Some((ip, ver));
        }
    }

    // 3. Global marketplace checkout (`~/.claude/plugins/marketplaces/<mp>/`)
    if let (Some(ref mp_dir), Some(mp_name)) = (&paths.plugin_marketplaces_dir, marketplace) {
        let mp_root = mp_dir.join(mp_name);
        if mp_root.is_dir() {
            if let Some(found) = find_plugin_dir_in_marketplace_manifest(&mp_root, short_name) {
                return Some(found);
            }
            for rel in [
                mp_root.join("plugins").join(short_name),
                mp_root.join(short_name),
            ] {
                if rel.is_dir() {
                    return Some((rel, None));
                }
            }
        }
    }

    // 4. Global plugin cache (`~/.claude/plugins/cache/<mp>/<short_name>/<latest_version>`)
    if let Some(mp_name) = marketplace {
        let pkg_cache_dir = paths.plugins_dir.join(mp_name).join(short_name);
        if pkg_cache_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&pkg_cache_dir) {
                let mut versions: Vec<(String, PathBuf)> = rd
                    .filter_map(|e| e.ok())
                    .filter_map(|e| {
                        let p = e.path();
                        let name = p.file_name()?.to_str()?.to_string();
                        if !name.starts_with('.') && p.is_dir() {
                            Some((name, p))
                        } else {
                            None
                        }
                    })
                    .collect();
                versions.sort_by(|a, b| b.0.cmp(&a.0));
                if let Some((ver, p)) = versions.into_iter().next() {
                    return Some((p, Some(ver)));
                }
            }
        }
    }

    None
}

fn claude_record_matches_exact_scope(
    record: &Value,
    is_global: bool,
    scope_label: &str,
    workspace_root: Option<&Path>,
) -> bool {
    let rec_scope = record.get("scope").and_then(|v| v.as_str()).unwrap_or("");
    if is_global {
        return rec_scope == "user";
    }
    let expected = if scope_label == "local" {
        "local"
    } else {
        "project"
    };
    if rec_scope != expected {
        return false;
    }
    let Some(ws) = workspace_root else {
        return false;
    };
    let Some(proj_str) = record.get("projectPath").and_then(|v| v.as_str()) else {
        return false;
    };
    is_same_path(Path::new(proj_str), ws)
}

fn claude_record_matches_scope(
    record: &Value,
    is_global: bool,
    _scope_label: &str,
    workspace_root: Option<&Path>,
) -> bool {
    let rec_scope = record.get("scope").and_then(|v| v.as_str()).unwrap_or("");
    if is_global {
        return rec_scope == "user";
    }
    // Include both `project` and `local` Claude plugins whenever operating on that workspace
    if !matches!(rec_scope, "project" | "local") {
        return false;
    }
    let Some(ws) = workspace_root else {
        return false;
    };
    let Some(proj_str) = record.get("projectPath").and_then(|v| v.as_str()) else {
        return false;
    };
    is_same_path(Path::new(proj_str), ws)
}

fn select_claude_plugin_record_for_scope<'a>(
    records: &'a [Value],
    paths: &HarnessPaths,
) -> Option<&'a Value> {
    if paths.is_global {
        return records
            .iter()
            .find(|r| r.get("scope").and_then(|v| v.as_str()) == Some("user"));
    }
    let preferred_scope = if paths.scope_label == "local" {
        "local"
    } else {
        "project"
    };
    if let Some(pref_rec) = records.iter().find(|r| {
        r.get("scope").and_then(|v| v.as_str()) == Some(preferred_scope)
            && claude_record_matches_scope(
                r,
                false,
                &paths.scope_label,
                paths.workspace_root.as_deref(),
            )
    }) {
        return Some(pref_rec);
    }
    records.iter().find(|r| {
        claude_record_matches_scope(
            r,
            false,
            &paths.scope_label,
            paths.workspace_root.as_deref(),
        )
    })
}

fn upsert_claude_installed_plugin(
    reg_path: &Path,
    plugin_key: &str,
    scope: &str,
    project_path: Option<&Path>,
    install_path: &Path,
    version: &str,
) -> Result<(), SyncError> {
    let mut root = read_json_object_or_empty(reg_path)?;
    root.entry("version".to_string())
        .or_insert_with(|| Value::Number(2.into()));
    let plugins_val = root
        .entry("plugins".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let plugins_map = plugins_val.as_object_mut().ok_or_else(|| {
        SyncError::InvalidArgument(format!(
            "'plugins' in {} must be a JSON object",
            reg_path.display()
        ))
    })?;

    let entries_val = plugins_map
        .entry(plugin_key.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    let entries = entries_val.as_array_mut().ok_or_else(|| {
        SyncError::InvalidArgument(format!(
            "plugin entry '{plugin_key}' in {} must be an array",
            reg_path.display()
        ))
    })?;

    let mut rec = Map::new();
    rec.insert("scope".to_string(), Value::String(scope.to_string()));
    if scope != "user" {
        if let Some(pp) = project_path {
            rec.insert(
                "projectPath".to_string(),
                Value::String(normalize_path_key(pp)),
            );
        }
    }
    rec.insert(
        "installPath".to_string(),
        Value::String(install_path.to_string_lossy().to_string()),
    );
    rec.insert("version".to_string(), Value::String(version.to_string()));

    // Replace existing matching scope record if present, else append
    let is_global = scope == "user";
    if let Some(existing) = entries.iter_mut().find(|r| {
        let rec_scope = r.get("scope").and_then(|v| v.as_str()).unwrap_or("");
        if is_global {
            rec_scope == "user"
        } else {
            rec_scope == scope
                && project_path.is_some_and(|ws| {
                    r.get("projectPath")
                        .and_then(|v| v.as_str())
                        .is_some_and(|p| is_same_path(Path::new(p), ws))
                })
        }
    }) {
        *existing = Value::Object(rec);
    } else {
        entries.push(Value::Object(rec));
    }

    write_sorted_json_object(reg_path, root)
}

/// Remove matching scope entry for `plugin_key` from `installed_plugins.json`.
/// Returns any `installPath`s that are NO LONGER referenced by ANY remaining entry in `installed_plugins.json`
/// so shared cache folders referenced by another scope are NEVER deleted!
fn remove_claude_installed_plugin_for_scope(
    reg_path: &Path,
    plugin_key: &str,
    scope: &str,
    project_path: Option<&Path>,
) -> Result<Vec<PathBuf>, SyncError> {
    if !reg_path.is_file() {
        return Ok(Vec::new());
    }
    let mut root = read_json_object_or_empty(reg_path)?;
    let Some(plugins_map) = root.get_mut("plugins").and_then(|v| v.as_object_mut()) else {
        return Ok(Vec::new());
    };

    let is_global = scope == "user";
    let mut candidate_removed_paths: Vec<PathBuf> = Vec::new();
    let mut remove_key = false;

    if let Some(entries) = plugins_map
        .get_mut(plugin_key)
        .and_then(|v| v.as_array_mut())
    {
        entries.retain(|r| {
            let matches = claude_record_matches_scope(r, is_global, scope, project_path);
            if matches {
                if let Some(ip) = r.get("installPath").and_then(|v| v.as_str()) {
                    candidate_removed_paths.push(PathBuf::from(ip));
                }
            }
            !matches
        });
        remove_key = entries.is_empty();
    }
    if remove_key {
        plugins_map.remove(plugin_key);
    }

    // Collect all remaining referenced installPaths across ALL plugins & scopes
    let mut still_referenced: Vec<PathBuf> = Vec::new();
    for val in plugins_map.values() {
        if let Some(arr) = val.as_array() {
            for r in arr {
                if let Some(ip) = r.get("installPath").and_then(|v| v.as_str()) {
                    still_referenced.push(PathBuf::from(ip));
                }
            }
        }
    }

    write_sorted_json_object(reg_path, root)?;

    let orphaned = candidate_removed_paths
        .into_iter()
        .filter(|cand| !still_referenced.iter().any(|refp| is_same_path(cand, refp)))
        .collect();
    Ok(orphaned)
}

fn set_claude_plugin_enabled_in_settings(
    settings_path: &Path,
    plugin_key: &str,
    enabled: Option<bool>,
) -> Result<(), SyncError> {
    if enabled.is_none() && !settings_path.is_file() {
        return Ok(());
    }
    let mut root = read_json_object_or_empty(settings_path)?;
    match enabled {
        Some(flag) => {
            let ep_val = root
                .entry("enabledPlugins".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(ep_map) = ep_val.as_object_mut() {
                ep_map.insert(plugin_key.to_string(), Value::Bool(flag));
            }
            write_sorted_json_object(settings_path, root)?;
        }
        None => {
            let mut changed = false;
            if let Some(ep_map) = root
                .get_mut("enabledPlugins")
                .and_then(|v| v.as_object_mut())
            {
                changed = ep_map.remove(plugin_key).is_some();
            }
            if changed {
                write_sorted_json_object(settings_path, root)?;
            }
        }
    }
    Ok(())
}

fn collect_disabled_from_proj(proj_val: &Value, disabled: &mut HashSet<String>) {
    if let Some(arr) = proj_val
        .get("disabledMcpServers")
        .and_then(|v| v.as_array())
    {
        for item in arr {
            if let Some(n) = item.as_str() {
                disabled.insert(n.to_string());
            }
        }
    }
}

fn discover_synced_bucket_skills(
    synced_dir: &Path,
    out: &mut BTreeMap<String, CanonicalSkill>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    let Ok(buckets) = fs::read_dir(synced_dir) else {
        return Ok(());
    };
    let mut bucket_paths: Vec<PathBuf> =
        buckets.filter_map(|e| e.ok().map(|de| de.path())).collect();
    bucket_paths.sort();

    for bucket in bucket_paths {
        let Some(bname) = bucket.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if bname.starts_with('.') || !fs::metadata(&bucket).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        if bucket.join("SKILL.md").is_file() {
            if !out.contains_key(bname) {
                let raw = fs::read_to_string(bucket.join("SKILL.md"))
                    .map_err(|e| SyncError::io(bucket.join("SKILL.md"), e))?;
                let skill = parse_canonical_skill(bname, &raw, Some(bucket.clone()), false)?;
                out.insert(bname.to_string(), skill);
            }
            continue;
        }
        let Ok(children) = fs::read_dir(&bucket) else {
            continue;
        };
        let mut child_paths: Vec<PathBuf> = children
            .filter_map(|e| e.ok().map(|de| de.path()))
            .collect();
        child_paths.sort();
        for child in child_paths {
            let Some(sname) = child
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
            else {
                continue;
            };
            if sname.starts_with('.') || !fs::metadata(&child).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            let skill_md = child.join("SKILL.md");
            if !skill_md.is_file() {
                continue;
            }
            if out.contains_key(&sname) {
                warnings.push(format!(
                    "Synced claude.ai skill '{sname}' shadowed by local skill; keeping local skill"
                ));
                continue;
            }
            let raw = fs::read_to_string(&skill_md).map_err(|e| SyncError::io(&skill_md, e))?;
            let skill = parse_canonical_skill(&sname, &raw, Some(child), false)?;
            out.insert(sname, skill);
        }
    }
    Ok(())
}

fn annotate_claude_skill_warnings(skill: &mut CanonicalSkill) {
    if let Ok(parsed) = parse_markdown(&skill.raw_skill_md) {
        if let Some(fm) = parsed.frontmatter {
            let mut stripped_behavioral = Vec::new();
            for (k, _) in &fm {
                if let Some(ks) = k.as_str() {
                    if BEHAVIORAL_CLAUDE_SKILL_KEYS.contains(&ks) {
                        stripped_behavioral.push(ks.to_string());
                    }
                }
            }
            if !stripped_behavioral.is_empty() {
                stripped_behavioral.sort();
                skill.source_warnings.push(format!(
                    "Skill '{}': uses Claude-specific frontmatter field(s) that may not transfer identically: {}",
                    skill.name,
                    stripped_behavioral.join(", ")
                ));
            }
        }
    }
    if skill.body.contains("!`") || skill.body.contains("```!") {
        skill.source_warnings.push(format!(
            "Skill '{}': body uses Claude dynamic shell injection (!`...` / ```!); other harnesses treat these as literal text",
            skill.name
        ));
    }
}

pub fn parse_claude_tool(raw: &str) -> CanonicalTool {
    let base = raw.split('(').next().unwrap_or(raw).trim();
    match base {
        "Read" => CanonicalTool::Read,
        "Write" => CanonicalTool::Write,
        "Edit" | "MultiEdit" => CanonicalTool::Edit,
        "Bash" | "PowerShell" => CanonicalTool::Shell,
        "Grep" => CanonicalTool::Search,
        "Glob" => CanonicalTool::Glob,
        "WebFetch" => CanonicalTool::WebFetch,
        "WebSearch" => CanonicalTool::WebSearch,
        "Agent" | "Task" => CanonicalTool::Subagent,
        "SendMessage" => CanonicalTool::SendMessage,
        "AskUserQuestion" => CanonicalTool::AskUser,
        _ => CanonicalTool::Raw(raw.trim().to_string()),
    }
}

pub fn map_canonical_tool_to_claude(tool: &CanonicalTool) -> Option<&'static str> {
    match tool {
        CanonicalTool::Read => Some("Read"),
        CanonicalTool::Write => Some("Write"),
        CanonicalTool::Edit => Some("Edit"),
        CanonicalTool::Shell => Some("Bash"),
        CanonicalTool::Search => Some("Grep"),
        CanonicalTool::Glob => Some("Glob"),
        CanonicalTool::ListDir => Some("Glob"),
        CanonicalTool::WebFetch => Some("WebFetch"),
        CanonicalTool::WebSearch => Some("WebSearch"),
        CanonicalTool::Subagent => Some("Agent"),
        CanonicalTool::SendMessage => Some("SendMessage"),
        CanonicalTool::AskUser => Some("AskUserQuestion"),
        CanonicalTool::Raw(_) => None,
    }
}

pub fn parse_claude_model(model: &str) -> (ModelTier, Option<String>) {
    let lower = model.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "inherit" => (ModelTier::Inherit, None),
        "haiku" | "flash" => (ModelTier::Fast, None),
        "sonnet" => (ModelTier::Balanced, None),
        "opus" | "fable" | "pro" => (ModelTier::Pro, None),
        s if s.contains("haiku") || s.contains("flash") || s.contains("luna") => {
            (ModelTier::Fast, None)
        }
        s if s.contains("sonnet") => (ModelTier::Balanced, None),
        s if s.contains("opus") || s.contains("fable") || s.contains("pro") => {
            (ModelTier::Pro, None)
        }
        other => (
            ModelTier::Inherit,
            Some(format!(
                "unrecognized Claude model '{other}'; mapped to canonical 'inherit'"
            )),
        ),
    }
}

pub fn parse_claude_permission_mode(mode: &str) -> (ExecutionPolicy, Option<String>) {
    match mode.trim() {
        "plan" | "dontAsk" => (ExecutionPolicy::ReadOnly, None),
        "default" | "manual" | "acceptEdits" => (ExecutionPolicy::Sandbox, None),
        "auto" => (ExecutionPolicy::Auto, None),
        "bypassPermissions" => (
            ExecutionPolicy::FullAccess,
            Some("Claude permissionMode 'bypassPermissions' mapped to FullAccess".to_string()),
        ),
        other => (
            ExecutionPolicy::Sandbox,
            Some(format!(
                "unrecognized Claude permissionMode '{other}'; defaulted policy to Sandbox"
            )),
        ),
    }
}

pub(crate) fn parse_claude_agent_frontmatter(
    name: &str,
    desc: &str,
    fm: &Mapping,
    body: String,
) -> CanonicalAgent {
    let mut warnings = Vec::new();

    let (model_tier, raw_model) = match get_str(fm, "model") {
        Some(m) => {
            let (tier, warn) = parse_claude_model(m);
            if let Some(w) = warn {
                warnings.push(format!("Agent '{name}': {w}"));
            }
            (Some(tier), Some(m.trim().to_string()))
        }
        None => (None, None),
    };

    let policy = get_str(fm, "permissionMode").map(|perm| {
        let (p, warn) = parse_claude_permission_mode(perm);
        if let Some(w) = warn {
            warnings.push(format!("Agent '{name}': {w}"));
        }
        p
    });

    let reasoning_effort = get_str(fm, "effort").map(|s| s.trim().to_string());

    let tools = get_val(fm, "tools")
        .map(|v| {
            parse_string_or_list(v, false)
                .into_iter()
                .map(|t| parse_claude_tool(&t))
                .collect()
        })
        .unwrap_or_default();

    let disallowed_tools = get_val(fm, "disallowedTools")
        .map(|v| {
            parse_string_or_list(v, false)
                .into_iter()
                .map(|t| parse_claude_tool(&t))
                .collect()
        })
        .unwrap_or_default();

    let skills = get_val(fm, "skills")
        .map(|v| {
            parse_string_or_list(v, false)
                .into_iter()
                .map(|s| s.strip_prefix("skills/").unwrap_or(&s).to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut inline_mcp_servers = BTreeMap::new();
    if let Some(mcp_val) = get_val(fm, "mcpServers") {
        if let Some(seq) = mcp_val.as_sequence() {
            for item in seq {
                match item {
                    serde_yaml::Value::String(server_ref) => {
                        warnings.push(format!(
                            "Agent '{name}': MCP server reference '{server_ref}' is not inline (target subagents inherit configured global/workspace MCP servers)"
                        ));
                    }
                    serde_yaml::Value::Mapping(inline_map) => {
                        for (k, v) in inline_map {
                            let Some(sname) = k.as_str() else {
                                continue;
                            };
                            if let Ok(json_cfg) = serde_json::to_value(v) {
                                match parse_claude_mcp_entry(sname, &json_cfg, false) {
                                    Ok(srv) => {
                                        inline_mcp_servers.insert(sname.to_string(), srv);
                                    }
                                    Err(reason) => {
                                        warnings.push(format!(
                                            "Agent '{name}': skipped inline {reason}"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let mut stripped = Vec::new();
    for field in CLAUDE_ONLY_AGENT_FIELDS {
        if get_val(fm, field).is_some() {
            stripped.push(*field);
        }
    }
    if !stripped.is_empty() {
        warnings.push(format!(
            "Agent '{name}': Claude-only frontmatter field(s) may not transfer to other harnesses: {}",
            stripped.join(", ")
        ));
    }

    CanonicalAgent {
        name: name.to_string(),
        description: desc.to_string(),
        body,
        model_tier,
        raw_model,
        reasoning_effort,
        policy,
        mode: AgentMode::All,
        tools,
        disallowed_tools,
        skills,
        inline_mcp_servers,
        source_warnings: warnings,
    }
}

pub(crate) fn render_claude_agent(
    agent: &CanonicalAgent,
    opts: &AdapterWriteOptions,
) -> Result<(Vec<u8>, Vec<String>), SyncError> {
    let mut warnings = agent.source_warnings.clone();
    let mut fm = Mapping::new();
    insert_str(&mut fm, "name", &agent.name);
    insert_str(&mut fm, "description", &agent.description);

    if let Some(tier) = agent.model_tier {
        let claude_model = match tier {
            ModelTier::Fast => "haiku",
            ModelTier::Balanced => "sonnet",
            ModelTier::Pro => "opus",
            ModelTier::Inherit => "inherit",
        };
        insert_str(&mut fm, "model", claude_model);
    }

    if let Some(policy) = agent.policy {
        let perm = match policy {
            ExecutionPolicy::ReadOnly => "plan",
            ExecutionPolicy::Sandbox => "default",
            ExecutionPolicy::Auto => "auto",
            ExecutionPolicy::FullAccess => "bypassPermissions",
        };
        insert_str(&mut fm, "permissionMode", perm);
    }

    if let Some(ref effort) = agent.reasoning_effort {
        insert_str(&mut fm, "effort", effort);
    }

    if !agent.tools.is_empty() {
        let mut mapped = Vec::new();
        for t in &agent.tools {
            if let Some(ct) = map_canonical_tool_to_claude(t) {
                if !mapped.contains(&ct) {
                    mapped.push(ct);
                }
            }
        }
        if !mapped.is_empty() {
            insert_str(&mut fm, "tools", mapped.join(", "));
        }
    }

    if !agent.skills.is_empty() {
        let seq = agent
            .skills
            .iter()
            .map(|s| serde_yaml::Value::String(s.clone()))
            .collect();
        fm.insert(
            serde_yaml::Value::String("skills".to_string()),
            serde_yaml::Value::Sequence(seq),
        );
    }

    if !agent.inline_mcp_servers.is_empty() {
        let mut seq = Vec::new();
        for (sname, srv) in &agent.inline_mcp_servers {
            match render_claude_mcp_entry(srv, opts) {
                Ok((val, mw)) => {
                    warnings.extend(mw);
                    if let Ok(yaml_val) = serde_yaml::to_value(&val) {
                        let mut wrap = Mapping::new();
                        wrap.insert(serde_yaml::Value::String(sname.clone()), yaml_val);
                        seq.push(serde_yaml::Value::Mapping(wrap));
                    }
                }
                Err(reason) => warnings.push(format!("Agent '{}': {reason}", agent.name)),
            }
        }
        if !seq.is_empty() {
            fm.insert(
                serde_yaml::Value::String("mcpServers".to_string()),
                serde_yaml::Value::Sequence(seq),
            );
        }
    }

    let serialized = serialize_markdown(&fm, &agent.body)?;
    Ok((serialized.into_bytes(), warnings))
}

/// Parse one Claude Code MCP server JSON entry into `CanonicalMcpServer`.
pub fn parse_claude_mcp_entry(
    name: &str,
    claude_entry: &Value,
    is_disabled: bool,
) -> Result<CanonicalMcpServer, String> {
    let Some(obj) = claude_entry.as_object() else {
        return Err(format!("MCP server '{name}' entry is not a JSON object"));
    };

    let mut warnings = Vec::new();

    if obj.contains_key("headersHelper") {
        warnings.push(format!(
            "MCP server '{name}': dropped 'headersHelper' (dynamic header helper scripts are Claude-specific)"
        ));
    }
    if obj.contains_key("alwaysLoad") {
        warnings.push(format!(
            "MCP server '{name}': dropped 'alwaysLoad' (Claude-specific tool deferral setting)"
        ));
    }

    let explicit_type = obj.get("type").and_then(|v| v.as_str());
    let has_command = obj
        .get("command")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty());
    let has_url = obj
        .get("url")
        .or_else(|| obj.get("serverUrl"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty());

    let transport_kind = match explicit_type {
        Some(t) => t,
        None if has_command => "stdio",
        None if has_url => {
            return Err(format!(
                "MCP server '{name}' has a \"url\" but no \"type\" (Claude Code requires explicit \"type\": \"http\" / \"sse\" / \"ws\")"
            ));
        }
        None => {
            return Err(format!(
                "MCP server '{name}' has neither \"command\" nor \"type\"/\"url\""
            ));
        }
    };

    let transport = match transport_kind {
        "stdio" => {
            let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) else {
                return Err(format!(
                    "MCP server '{name}' declares stdio transport without 'command'"
                ));
            };
            let args = obj
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let env = extract_string_map(obj.get("env"));
            let cwd = obj
                .get("cwd")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            CanonicalMcpTransport::Stdio {
                command: cmd.to_string(),
                args,
                env,
                cwd,
            }
        }
        "http" | "streamable-http" => {
            let Some(url) = obj
                .get("url")
                .or_else(|| obj.get("serverUrl"))
                .and_then(|v| v.as_str())
            else {
                return Err(format!(
                    "MCP server '{name}' declares '{transport_kind}' transport without 'url'"
                ));
            };
            let headers = extract_string_map(obj.get("headers"));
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
        }
        "sse" => {
            let Some(url) = obj.get("url").and_then(|v| v.as_str()) else {
                return Err(format!(
                    "MCP server '{name}' declares 'sse' transport without 'url'"
                ));
            };
            CanonicalMcpTransport::Sse {
                url: url.to_string(),
                headers: extract_string_map(obj.get("headers")),
            }
        }
        "ws" => {
            let Some(url) = obj.get("url").and_then(|v| v.as_str()) else {
                return Err(format!(
                    "MCP server '{name}' declares 'ws' transport without 'url'"
                ));
            };
            CanonicalMcpTransport::Ws {
                url: url.to_string(),
                headers: extract_string_map(obj.get("headers")),
            }
        }
        "sdk" => {
            return Err(format!(
                "MCP server '{name}' uses in-process 'sdk' transport which cannot be synced"
            ));
        }
        other => {
            return Err(format!(
                "MCP server '{name}' has unsupported transport type '{other}'"
            ));
        }
    };

    // Claude `timeout` is in milliseconds -> canonical seconds (ceiling)
    let timeout_seconds = if let Some(ms) = obj.get("timeout").and_then(|v| v.as_i64()) {
        if ms > 0 {
            Some(((ms + 999) / 1000).max(1))
        } else if ms < 0 {
            Some(-1)
        } else {
            None
        }
    } else {
        obj.get("timeoutSeconds").and_then(|v| v.as_i64())
    };

    let entry_disabled = obj
        .get("disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Ok(CanonicalMcpServer {
        name: name.to_string(),
        transport,
        timeout_seconds,
        disabled: is_disabled || entry_disabled,
        enabled_tools: Vec::new(),
        disabled_tools: Vec::new(),
        description: None,
        source_warnings: warnings,
    })
}

/// Render a `CanonicalMcpServer` into Claude Code's `.mcp.json` / `~/.claude.json` entry format.
pub fn render_claude_mcp_entry(
    server: &CanonicalMcpServer,
    opts: &AdapterWriteOptions,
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

    let mut out = BTreeMap::<String, Value>::new();
    match &effective.transport {
        CanonicalMcpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            out.insert("type".to_string(), Value::String("stdio".to_string()));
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
            out.insert("type".to_string(), Value::String("http".to_string()));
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
                if !om.is_empty() {
                    out.insert("oauth".to_string(), Value::Object(om));
                }
            }
        }
        CanonicalMcpTransport::Sse { url, headers } => {
            out.insert("type".to_string(), Value::String("sse".to_string()));
            out.insert("url".to_string(), Value::String(url.clone()));
            if !headers.is_empty() {
                let m: Map<String, Value> = headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                out.insert("headers".to_string(), Value::Object(m));
            }
        }
        CanonicalMcpTransport::Ws { url, headers } => {
            out.insert("type".to_string(), Value::String("ws".to_string()));
            out.insert("url".to_string(), Value::String(url.clone()));
            if !headers.is_empty() {
                let m: Map<String, Value> = headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                out.insert("headers".to_string(), Value::Object(m));
            }
        }
    }

    if let Some(secs) = effective.timeout_seconds {
        if secs > 0 {
            out.insert("timeout".to_string(), Value::Number((secs * 1000).into()));
        }
    }
    if effective.disabled {
        warnings.push(format!(
            "MCP server '{}' was disabled in source; Claude tracks disabled servers in settings.json (disabledMcpjsonServers)",
            server.name
        ));
    }

    // Claude natively supports `${VAR}` expansion; no warning needed for unexpanded placeholders
    let _ = canonical_mcp_has_env_placeholders(&effective);

    let map: Map<String, Value> = out.into_iter().collect();
    Ok((Value::Object(map), warnings))
}

fn extract_string_map(val: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(obj) = val.and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_claude_mcp_transports_and_timeouts() {
        let stdio = json!({
            "type": "stdio",
            "command": "npx",
            "args": ["-y", "srv"],
            "env": {"FOO": "bar"},
            "timeout": 1500
        });
        let srv = parse_claude_mcp_entry("s1", &stdio, true).unwrap();
        assert_eq!(srv.timeout_seconds, Some(2));
        assert!(srv.disabled);
        assert!(matches!(srv.transport, CanonicalMcpTransport::Stdio { .. }));

        // url without type -> error
        assert!(parse_claude_mcp_entry("bad", &json!({"url": "https://x"}), false).is_err());
        // sdk -> error
        assert!(parse_claude_mcp_entry("sdk", &json!({"type": "sdk"}), false).is_err());
    }

    #[test]
    fn claude_clear_all_mcp_servers_preserves_account_and_other_projects() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cj = tmp.path().join(".claude.json");
        let proj_a = tmp.path().join("repo-a");
        let proj_b = tmp.path().join("repo-b");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();

        fs::write(
            &cj,
            serde_json::to_string_pretty(&json!({
                "oauthAccount": { "email": "dev@example.com" },
                "mcpServers": {
                    "global-srv": { "type": "stdio", "command": "g" }
                },
                "projects": {
                    proj_a.to_string_lossy().to_string(): {
                        "hasTrustDialogAccepted": true,
                        "mcpServers": { "local-a": { "type": "stdio", "command": "a" } }
                    },
                    proj_b.to_string_lossy().to_string(): {
                        "mcpServers": { "local-b": { "type": "stdio", "command": "b" } }
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let adapter = ClaudeAdapter;

        // 1. Global clear: wipes only top-level mcpServers
        let global_paths = HarnessPaths {
            harness: Harness::Claude,
            scope_label: "global".to_string(),
            is_global: true,
            root_dir: tmp.path().join(".claude"),
            skills_dir: tmp.path().join(".claude/skills"),
            extra_read_skills_dirs: vec![],
            commands_dir: None,
            agents_dir: tmp.path().join(".claude/agents"),
            mcp_file: cj.clone(),
            plugins_dir: tmp.path().join(".claude/plugins/cache"),
            plugin_registry_file: Some(tmp.path().join(".claude/plugins/installed_plugins.json")),
            plugin_config_file: Some(tmp.path().join(".claude/settings.json")),
            claude_json: Some(cj.clone()),
            local_project_key: Some(tmp.path().to_path_buf()),
            settings_files: vec![],
            cli_skills_dir: None,
            shared_gemini_skills_dir: None,
            workspace_root: None,
            instructions_file: tmp.path().join(".claude/CLAUDE.md"),
            instructions_read_candidates: vec![tmp.path().join(".claude/CLAUDE.md")],
            plugin_marketplaces_dir: None,
        };
        let removed_g = adapter.clear_all_mcp_servers(&global_paths, false).unwrap();
        assert_eq!(removed_g, vec!["global-srv"]);
        let after_g: Value = serde_json::from_str(&fs::read_to_string(&cj).unwrap()).unwrap();
        assert_eq!(after_g["oauthAccount"]["email"], "dev@example.com");
        assert!(after_g["mcpServers"].as_object().unwrap().is_empty());
        assert!(
            after_g["projects"][proj_a.to_string_lossy().as_ref()]["mcpServers"]["local-a"]
                .is_object()
        );

        // 2. Local clear for repo-a: wipes only repo-a's mcpServers, keeps repo-b & trust flag
        let local_paths = HarnessPaths {
            harness: Harness::Claude,
            scope_label: "local".to_string(),
            is_global: false,
            root_dir: proj_a.join(".claude"),
            skills_dir: proj_a.join(".claude/skills"),
            extra_read_skills_dirs: vec![],
            commands_dir: None,
            agents_dir: proj_a.join(".claude/agents"),
            mcp_file: proj_a.join(".mcp.json"),
            plugins_dir: tmp.path().join(".claude/plugins/cache"),
            plugin_registry_file: Some(tmp.path().join(".claude/plugins/installed_plugins.json")),
            plugin_config_file: Some(proj_a.join(".claude/settings.local.json")),
            claude_json: Some(cj.clone()),
            local_project_key: Some(proj_a.clone()),
            settings_files: vec![],
            cli_skills_dir: None,
            shared_gemini_skills_dir: None,
            workspace_root: Some(proj_a.clone()),
            instructions_file: proj_a.join("CLAUDE.md"),
            instructions_read_candidates: vec![proj_a.join("CLAUDE.md")],
            plugin_marketplaces_dir: None,
        };
        let (eff_file, listed_l, _) = adapter.list_cleanable_mcp_servers(&local_paths).unwrap();
        assert_eq!(eff_file, cj);
        assert_eq!(listed_l, vec!["local-a"]);

        let removed_l = adapter.clear_all_mcp_servers(&local_paths, false).unwrap();
        assert_eq!(removed_l, vec!["local-a"]);
        let after_l: Value = serde_json::from_str(&fs::read_to_string(&cj).unwrap()).unwrap();
        assert_eq!(
            after_l["projects"][proj_a.to_string_lossy().as_ref()]["hasTrustDialogAccepted"],
            true
        );
        assert!(
            after_l["projects"][proj_a.to_string_lossy().as_ref()]["mcpServers"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        assert!(
            after_l["projects"][proj_b.to_string_lossy().as_ref()]["mcpServers"]["local-b"]
                .is_object()
        );
    }
}
