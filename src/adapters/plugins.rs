use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use toml_edit::DocumentMut;
use walkdir::WalkDir;

use crate::adapters::agy::{parse_agy_mcp_entry, render_agy_agent, render_agy_mcp_entry};
use crate::adapters::claude::{
    parse_claude_agent_frontmatter, parse_claude_mcp_entry, render_claude_agent,
    render_claude_mcp_entry,
};
use crate::adapters::codex::{parse_codex_model_tier, render_codex_agent_toml};
use crate::adapters::opencode::{render_opencode_agent_md, render_opencode_mcp_entry};
use crate::adapters::pi::{render_pi_agent_md, render_pi_mcp_entry};
use crate::adapters::{
    discover_legacy_commands_as_skills, discover_standard_skill_dirs, parse_canonical_skill,
    read_json_object_or_empty, render_standard_skill_md, validate_agent_name,
    write_sorted_json_object, AdapterWriteOptions,
};
use crate::error::SyncError;
use crate::frontmatter::{get_str, parse_markdown, synthesize_description_from_body};
use crate::fs_utils::{
    atomic_write, copy_dir_recursive_with_override, hash_directory_with_override,
};
use crate::model::{
    rewrite_canonical_mcp_var, AgentMode, CanonicalAgent, CanonicalMcpServer, CanonicalPlugin,
    CanonicalSkill, CategoryReport, Harness, ItemAction, ItemOutcome, OpenCodeSchema,
};
use crate::state::{ManagedPlugin, SyncManifest};

#[derive(Debug, Clone, Default)]
pub struct ReadPluginsResult {
    pub plugins: BTreeMap<String, CanonicalPlugin>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LoadedPluginContents {
    pub skills: BTreeMap<String, CanonicalSkill>,
    pub agents: BTreeMap<String, CanonicalAgent>,
    pub mcp_servers: BTreeMap<String, CanonicalMcpServer>,
    pub hooks_file: Option<PathBuf>,
    pub rules_files: Vec<PathBuf>,
    pub opencode_plugin_files: Vec<PathBuf>,
    pub pi_extension_files: Vec<PathBuf>,
    pub lsp_servers: Vec<String>,
    pub is_lsp_plugin: bool,
    pub warnings: Vec<String>,
}

pub type PluginMetadataTuple = (
    String,
    String,
    Option<String>,
    Option<Value>,
    Option<String>,
    Option<Value>,
    Option<String>,
    Vec<String>,
);

/// Parse metadata fields from a plugin manifest JSON object (`plugin.json` or `package.json`).
pub fn extract_manifest_metadata(
    manifest: Option<&Map<String, Value>>,
    fallback_name: &str,
    fallback_version: &str,
) -> PluginMetadataTuple {
    let name = manifest
        .and_then(|m| m.get("name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();
    let version = manifest
        .and_then(|m| m.get("version"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_version)
        .to_string();
    let description = manifest
        .and_then(|m| m.get("description"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let author = manifest.and_then(|m| m.get("author")).cloned();
    let homepage = manifest
        .and_then(|m| m.get("homepage"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let repository = manifest.and_then(|m| m.get("repository")).cloned();
    let license = manifest
        .and_then(|m| m.get("license"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let keywords = manifest
        .and_then(|m| m.get("keywords"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    (
        name,
        version,
        description,
        author,
        homepage,
        repository,
        license,
        keywords,
    )
}

/// Load all skills, agents, MCP servers, rules, hooks, and native extension/plugin files from a
/// plugin directory on disk.
pub fn load_plugin_contents_from_dir(
    source_dir: &Path,
    manifest_json: Option<&Map<String, Value>>,
    include_commands: bool,
) -> Result<LoadedPluginContents, SyncError> {
    let mut out = LoadedPluginContents::default();

    // 1. Skills: respect explicit manifest `"skills"` array/string (or Pi `package.json` `pi.skills`)
    let mut explicit_skill_paths: Vec<String> = Vec::new();
    if let Some(m) = manifest_json {
        match m.get("skills") {
            Some(Value::String(s)) if !s.trim().is_empty() => {
                explicit_skill_paths.push(s.trim().to_string());
            }
            Some(Value::Array(arr)) => {
                for v in arr {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        explicit_skill_paths.push(s.to_string());
                    }
                }
            }
            _ => {}
        }
        if explicit_skill_paths.is_empty() {
            if let Some(pi_skills) = m
                .get("pi")
                .and_then(|v| v.as_object())
                .and_then(|p| p.get("skills"))
                .and_then(|v| v.as_array())
            {
                for v in pi_skills {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        explicit_skill_paths.push(s.to_string());
                    }
                }
            }
        }
    }

    if !explicit_skill_paths.is_empty() {
        for rel in &explicit_skill_paths {
            let p = source_dir.join(rel.trim_start_matches("./"));
            let skill_md = p.join("SKILL.md");
            if skill_md.is_file() {
                if let Some(slug) = p.file_name().and_then(|n| n.to_str()) {
                    let raw =
                        fs::read_to_string(&skill_md).map_err(|e| SyncError::io(&skill_md, e))?;
                    match parse_canonical_skill(slug, &raw, Some(p.clone()), false) {
                        Ok(skill) => {
                            out.skills.insert(slug.to_string(), skill);
                        }
                        Err(e) => out
                            .warnings
                            .push(format!("Skipped plugin skill {}: {e}", p.display())),
                    }
                }
            } else if p.is_dir() {
                discover_nested_or_standard_skills(&p, &mut out.skills, &mut out.warnings)?;
            }
        }
    } else {
        let skills_root = source_dir.join("skills");
        if skills_root.is_dir() {
            discover_nested_or_standard_skills(&skills_root, &mut out.skills, &mut out.warnings)?;
        }
    }

    if include_commands {
        let cmds_dir = source_dir.join("commands");
        if cmds_dir.is_dir() {
            discover_legacy_commands_as_skills(&cmds_dir, &mut out.skills, &mut out.warnings)?;
        }
    }

    // 2. Agents (`agents/**/*.md` and `agents/*.toml`)
    let agents_dir = source_dir.join("agents");
    if agents_dir.is_dir() {
        discover_plugin_agents(&agents_dir, &mut out.agents, &mut out.warnings)?;
    }

    // 3. MCP servers (`.mcp.json`, `mcp_config.json`, `mcp.json`)
    for mcp_filename in [".mcp.json", "mcp_config.json", "mcp.json"] {
        let mcp_path = source_dir.join(mcp_filename);
        if mcp_path.is_file() {
            load_plugin_mcp_file(&mcp_path, &mut out.mcp_servers, &mut out.warnings)?;
        }
    }

    // 4. Hooks (`hooks/hooks.json` or `hooks.json`)
    for hook_rel in ["hooks/hooks.json", "hooks.json"] {
        let hp = source_dir.join(hook_rel);
        if hp.is_file() {
            out.hooks_file = Some(hp);
            break;
        }
    }

    // 5. Rules (`rules/*.md` + root `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, deduplicated by canonical path)
    let mut seen_rule_paths: HashSet<PathBuf> = HashSet::new();
    let rules_dir = source_dir.join("rules");
    if rules_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&rules_dir) {
            let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|de| de.path())).collect();
            entries.sort();
            for p in entries {
                if p.is_file() && p.extension().is_some_and(|e| e == "md") {
                    let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                    if seen_rule_paths.insert(canon) {
                        out.rules_files.push(p);
                    }
                }
            }
        }
    }
    for root_rule in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
        let p = source_dir.join(root_rule);
        if p.is_file() {
            let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if seen_rule_paths.insert(canon) {
                out.rules_files.push(p);
            }
        }
    }

    // 6. Native OpenCode JS/TS plugin files (`.opencode/plugins/*.js|ts`)
    let oc_plugins_dir = source_dir.join(".opencode").join("plugins");
    if oc_plugins_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&oc_plugins_dir) {
            let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|de| de.path())).collect();
            entries.sort();
            for p in entries {
                if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e == "js" || e == "ts" || e == "mjs")
                {
                    out.opencode_plugin_files.push(p);
                }
            }
        }
    }

    // 7. Native Pi extension files (`extensions/*.ts|js` or `package.json` `pi.extensions`)
    let mut seen_ext: HashSet<PathBuf> = HashSet::new();
    if let Some(pi_exts) = manifest_json
        .and_then(|m| m.get("pi"))
        .and_then(|v| v.as_object())
        .and_then(|p| p.get("extensions"))
        .and_then(|v| v.as_array())
    {
        for v in pi_exts {
            if let Some(rel) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let p = source_dir.join(rel.trim_start_matches("./"));
                if p.is_file() && seen_ext.insert(p.clone()) {
                    out.pi_extension_files.push(p);
                } else if p.is_dir() {
                    collect_js_ts_files(&p, &mut seen_ext, &mut out.pi_extension_files);
                }
            }
        }
    }
    let ext_dir = source_dir.join("extensions");
    if ext_dir.is_dir() {
        collect_js_ts_files(&ext_dir, &mut seen_ext, &mut out.pi_extension_files);
    }

    // 8. Language Server Protocol (LSP) definitions (`.lsp.json`, `lsp.json`, or manifest `lspServers`)
    let mut lsp_set: BTreeSet<String> = BTreeSet::new();
    for lsp_filename in [".lsp.json", "lsp.json"] {
        let lsp_path = source_dir.join(lsp_filename);
        if lsp_path.is_file() {
            out.is_lsp_plugin = true;
            if let Ok(obj) = read_json_object_or_empty(&lsp_path) {
                if let Some(inner) = obj.get("lspServers").and_then(|v| v.as_object()) {
                    lsp_set.extend(inner.keys().cloned());
                } else {
                    lsp_set.extend(obj.keys().cloned());
                }
            }
        }
    }
    if let Some(lsp_val) = manifest_json.and_then(|m| m.get("lspServers")) {
        match lsp_val {
            Value::Object(m) => {
                out.is_lsp_plugin = true;
                lsp_set.extend(m.keys().cloned());
            }
            Value::String(rel) if !rel.trim().is_empty() => {
                out.is_lsp_plugin = true;
                let rel_path = source_dir.join(rel.trim().trim_start_matches("./"));
                if rel_path.is_file() {
                    if let Ok(obj) = read_json_object_or_empty(&rel_path) {
                        lsp_set.extend(obj.keys().cloned());
                    }
                }
            }
            _ => {}
        }
    }
    out.lsp_servers = lsp_set.into_iter().collect();

    Ok(out)
}

/// Infer whether a plugin is an LSP (Language Server Protocol) plugin even when `strict: false`
/// leaves only a `README.md` in the local cache directory.
pub fn infer_is_lsp_plugin(
    name: &str,
    description: Option<&str>,
    source_dir: &Path,
    contents: &LoadedPluginContents,
) -> bool {
    if contents.is_lsp_plugin || !contents.lsp_servers.is_empty() {
        return true;
    }
    let has_portable = !contents.skills.is_empty()
        || !contents.agents.is_empty()
        || !contents.mcp_servers.is_empty()
        || !contents.rules_files.is_empty()
        || !contents.opencode_plugin_files.is_empty()
        || !contents.pi_extension_files.is_empty();
    if has_portable {
        return false;
    }

    let lower_name = name.to_ascii_lowercase();
    if lower_name.ends_with("-lsp")
        || lower_name.ends_with("_lsp")
        || lower_name == "lsp"
        || lower_name.contains("-lsp-")
        || lower_name.contains("language-server")
    {
        return true;
    }
    if description.is_some_and(|d| d.to_ascii_lowercase().contains("language server")) {
        return true;
    }
    let readme = source_dir.join("README.md");
    if readme.is_file() {
        if let Ok(text) = fs::read_to_string(&readme) {
            let head: String = text.lines().take(12).collect::<Vec<_>>().join(" ");
            if head.to_ascii_lowercase().contains("language server") {
                return true;
            }
        }
    }
    false
}

/// Compatibility classification for cloning a `CanonicalPlugin` onto a specific target harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginCompatibility {
    Compatible,
    Incompatible { reason: String },
}

/// Determine whether `plugin` contains capabilities supported by `target`.
pub fn check_plugin_compatibility(
    plugin: &CanonicalPlugin,
    target: Harness,
) -> PluginCompatibility {
    let has_declarative = !plugin.skills.is_empty()
        || !plugin.agents.is_empty()
        || !plugin.mcp_servers.is_empty()
        || !plugin.rules_files.is_empty();
    if has_declarative {
        return PluginCompatibility::Compatible;
    }
    if target == Harness::Opencode && !plugin.opencode_plugin_files.is_empty() {
        return PluginCompatibility::Compatible;
    }
    if target == Harness::Pi && !plugin.pi_extension_files.is_empty() {
        return PluginCompatibility::Compatible;
    }
    if target == Harness::Claude && (!plugin.lsp_servers.is_empty() || plugin.is_lsp_plugin) {
        return PluginCompatibility::Compatible;
    }

    let reason = if !plugin.lsp_servers.is_empty() || plugin.is_lsp_plugin {
        if target == Harness::Opencode {
            "LSP plugin (Claude-only; OpenCode configures built-in LSP in opencode.json)"
                .to_string()
        } else {
            format!("LSP plugin (Claude-only; not supported by {})", target.id())
        }
    } else if plugin.hooks_file.is_some() {
        format!(
            "Hooks/UI-only plugin (harness-specific; not portable to {})",
            target.id()
        )
    } else if !plugin.opencode_plugin_files.is_empty() {
        format!("OpenCode JS/TS plugin (not supported by {})", target.id())
    } else if !plugin.pi_extension_files.is_empty() {
        format!("Pi extension plugin (not supported by {})", target.id())
    } else {
        format!("No portable skills/agents/MCP/rules for {}", target.id())
    };
    PluginCompatibility::Incompatible { reason }
}

/// Partition `targets` into `(supported_targets, unsupported_with_reasons)` for `plugin`.
pub fn check_plugin_compatibility_for_targets(
    plugin: &CanonicalPlugin,
    targets: &[Harness],
) -> (Vec<Harness>, Vec<(Harness, String)>) {
    let mut supported = Vec::new();
    let mut unsupported = Vec::new();
    for &t in targets {
        match check_plugin_compatibility(plugin, t) {
            PluginCompatibility::Compatible => supported.push(t),
            PluginCompatibility::Incompatible { reason } => unsupported.push((t, reason)),
        }
    }
    (supported, unsupported)
}

/// Format a concise single-line reason when a plugin is unsupported across target harnesses.
pub fn summarize_incompatible_plugin_reason(
    plugin: &CanonicalPlugin,
    unsupported: &[(Harness, String)],
) -> String {
    let targets_list = unsupported
        .iter()
        .map(|(h, _)| h.id())
        .collect::<Vec<_>>()
        .join(", ");
    if !plugin.lsp_servers.is_empty() || plugin.is_lsp_plugin {
        format!("LSP plugin (Claude-only; not supported by {targets_list})")
    } else if plugin.hooks_file.is_some() {
        format!("Hooks/UI-only plugin (harness-specific; not portable to {targets_list})")
    } else if !plugin.opencode_plugin_files.is_empty() {
        format!("OpenCode JS/TS plugin (not supported by {targets_list})")
    } else if !plugin.pi_extension_files.is_empty() {
        format!("Pi extension plugin (not supported by {targets_list})")
    } else {
        format!("No portable skills/agents/MCP/rules for {targets_list}")
    }
}

/// Summarize an on-disk plugin directory for duplicate review previews.
pub fn summarize_plugin_dir(dir: &Path) -> String {
    let manifest_obj = [
        dir.join("plugin.json"),
        dir.join(".claude-plugin").join("plugin.json"),
        dir.join(".codex-plugin").join("plugin.json"),
        dir.join("package.json"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .and_then(|p| read_json_object_or_empty(&p).ok());

    let (_name, version, _desc, _auth, _hp, _repo, _lic, _kw) =
        extract_manifest_metadata(manifest_obj.as_ref(), "plugin", "1.0.0");
    match load_plugin_contents_from_dir(dir, manifest_obj.as_ref(), false) {
        Ok(c) => format!(
            "v{version}, {} skill(s), {} agent(s), {} MCP",
            c.skills.len(),
            c.agents.len(),
            c.mcp_servers.len()
        ),
        Err(_) => format!("v{version} (existing plugin directory)"),
    }
}

/// Inspect a target directory-based plugin location (plus optional cross-marketplace/version conflict).
/// Returns `Some((target_path, matches_desired, target_summary))` when an existing plugin is found.
pub fn inspect_dir_plugin_target<StageFn>(
    plugin: &CanonicalPlugin,
    primary_dir: &Path,
    cross_source_conflict: Option<(PathBuf, String)>,
    mut stage_fn: StageFn,
) -> Result<Option<(PathBuf, bool, String)>, SyncError>
where
    StageFn: FnMut(&CanonicalPlugin, &Path) -> Result<Vec<String>, SyncError>,
{
    if primary_dir.exists() {
        let stage_tmp = tempfile::TempDir::new().map_err(|e| SyncError::io("<tempdir>", e))?;
        let _ = stage_fn(plugin, stage_tmp.path())?;
        let desired_hash = hash_directory_with_override(stage_tmp.path(), None)?;
        let existing_hash = hash_directory_with_override(primary_dir, None)?;
        let summary = summarize_plugin_dir(primary_dir);
        return Ok(Some((
            primary_dir.to_path_buf(),
            existing_hash == desired_hash,
            summary,
        )));
    }
    if let Some((alt_path, alt_summary)) = cross_source_conflict {
        return Ok(Some((alt_path, false, alt_summary)));
    }
    Ok(None)
}

fn collect_js_ts_files(dir: &Path, seen: &mut HashSet<PathBuf>, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = fs::read_dir(dir) {
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|de| de.path())).collect();
        entries.sort();
        for p in entries {
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e == "ts" || e == "js" || e == "mjs")
                && seen.insert(p.clone())
            {
                out.push(p);
            }
        }
    }
}

fn discover_nested_or_standard_skills(
    skills_root: &Path,
    out: &mut BTreeMap<String, CanonicalSkill>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    discover_standard_skill_dirs(skills_root, &[], out, warnings)?;

    // Also handle 2-level nested skill categories (e.g. `skills/engineering/tdd/SKILL.md`)
    let Ok(rd) = fs::read_dir(skills_root) else {
        return Ok(());
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|de| de.path())).collect();
    entries.sort();
    for entry in entries {
        let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if fs::metadata(&entry).is_ok_and(|m| m.is_dir()) && !entry.join("SKILL.md").is_file() {
            discover_standard_skill_dirs(&entry, &[], out, warnings)?;
        }
    }
    Ok(())
}

fn discover_plugin_agents(
    agents_dir: &Path,
    out: &mut BTreeMap<String, CanonicalAgent>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    let mut files: Vec<PathBuf> = WalkDir::new(agents_dir)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .collect();
    files.sort();

    for file_path in files {
        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        if ext == "md" {
            let raw = fs::read_to_string(&file_path).map_err(|e| SyncError::io(&file_path, e))?;
            let parsed = match parse_markdown(&raw) {
                Ok(p) => p,
                Err(e) => {
                    warnings.push(format!(
                        "Skipped plugin agent {}: invalid YAML ({e})",
                        file_path.display()
                    ));
                    continue;
                }
            };
            let Some(fm) = parsed.frontmatter else {
                continue;
            };
            let derived_name = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| {
                    if s.eq_ignore_ascii_case("agent") {
                        file_path
                            .parent()
                            .and_then(|p| p.file_name())
                            .and_then(|n| n.to_str())
                            .unwrap_or(s)
                            .to_string()
                    } else {
                        s.to_string()
                    }
                })
                .unwrap_or_default();
            let name = get_str(&fm, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or(derived_name);
            if name.is_empty() || validate_agent_name(&name).is_some() {
                continue;
            }
            let desc = get_str(&fm, "description")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| synthesize_description_from_body(&parsed.body, &name));
            let agent = parse_claude_agent_frontmatter(&name, &desc, &fm, parsed.body);
            out.insert(name, agent);
        } else if ext == "toml" {
            let raw = fs::read_to_string(&file_path).map_err(|e| SyncError::io(&file_path, e))?;
            let Ok(doc) = raw.parse::<DocumentMut>() else {
                continue;
            };
            let Some(name) = doc.get("name").and_then(|v| v.as_str()).map(str::trim) else {
                continue;
            };
            if validate_agent_name(name).is_some() {
                continue;
            }
            let Some(description) = doc
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(instructions) = doc.get("developer_instructions").and_then(|v| v.as_str())
            else {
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
            out.insert(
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
    }
    Ok(())
}

/// Load MCP servers from a plugin MCP file, handling BOTH wrapped `{"mcpServers": {...}}`
/// AND bare top-level server maps `{"docs-mcp": {"type": "http", ...}}` (as used in Claude plugins).
pub fn load_plugin_mcp_file(
    path: &Path,
    out: &mut BTreeMap<String, CanonicalMcpServer>,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    let root = read_json_object_or_empty(path)?;
    let servers_map: &Map<String, Value> = match root.get("mcpServers").and_then(|v| v.as_object())
    {
        Some(m) => m,
        None => &root,
    };

    for (name, val) in servers_map {
        if !val.is_object() {
            continue;
        }
        // Try AGY parser if `serverUrl` is present, otherwise Claude parser (and fallback to AGY)
        let parsed = if val.get("serverUrl").is_some() {
            parse_agy_mcp_entry(name, val)
        } else {
            parse_claude_mcp_entry(name, val, false).or_else(|_| parse_agy_mcp_entry(name, val))
        };
        match parsed {
            Ok(srv) => {
                out.insert(name.clone(), srv);
            }
            Err(reason) => warnings.push(format!(
                "Skipped plugin MCP server '{name}' in {}: {reason}",
                path.display()
            )),
        }
    }

    Ok(())
}

/// Build a clean plugin manifest JSON object with standard portable metadata fields.
pub fn build_clean_plugin_manifest_json(plugin: &CanonicalPlugin) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("name".to_string(), Value::String(plugin.name.clone()));
    map.insert("version".to_string(), Value::String(plugin.version.clone()));
    if let Some(ref desc) = plugin.description {
        map.insert("description".to_string(), Value::String(desc.clone()));
    }
    if let Some(ref author) = plugin.author {
        map.insert("author".to_string(), author.clone());
    }
    if let Some(ref homepage) = plugin.homepage {
        map.insert("homepage".to_string(), Value::String(homepage.clone()));
    }
    if let Some(ref repo) = plugin.repository {
        map.insert("repository".to_string(), repo.clone());
    }
    if let Some(ref license) = plugin.license {
        map.insert("license".to_string(), Value::String(license.clone()));
    }
    if !plugin.keywords.is_empty() {
        map.insert(
            "keywords".to_string(),
            Value::Array(
                plugin
                    .keywords
                    .iter()
                    .map(|k| Value::String(k.clone()))
                    .collect(),
            ),
        );
    }
    map
}

pub fn write_consolidated_rules(rules_files: &[PathBuf], dest: &Path) -> Result<(), SyncError> {
    let mut sections = Vec::new();
    for p in rules_files {
        let content = fs::read_to_string(p).map_err(|e| SyncError::io(p, e))?;
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            sections.push(trimmed.to_string());
        }
    }
    if !sections.is_empty() {
        let mut combined = sections.join("\n\n---\n\n");
        combined.push('\n');
        atomic_write(dest, combined.as_bytes())?;
    }
    Ok(())
}

fn copy_optional_doc_files(source_dir: &Path, stage_dir: &Path) -> Result<(), SyncError> {
    for fname in ["README.md", "LICENSE", "LICENSE.md"] {
        let src = source_dir.join(fname);
        if src.is_file() {
            let bytes = fs::read(&src).map_err(|e| SyncError::io(&src, e))?;
            atomic_write(&stage_dir.join(fname), &bytes)?;
        }
    }
    Ok(())
}

fn write_staged_skills(
    plugin: &CanonicalPlugin,
    stage_dir: &Path,
    opts: &AdapterWriteOptions,
    keep_disable_model_invocation: bool,
    keep_allowed_tools: bool,
    warnings: &mut Vec<String>,
) -> Result<(), SyncError> {
    if plugin.skills.is_empty() {
        return Ok(());
    }
    let skills_root = stage_dir.join("skills");
    fs::create_dir_all(&skills_root).map_err(|e| SyncError::io(&skills_root, e))?;
    for (slug, skill) in &plugin.skills {
        let (skill_md_bytes, w) = render_standard_skill_md(
            skill,
            opts.raw_skills,
            keep_disable_model_invocation,
            keep_allowed_tools,
        )?;
        warnings.extend(w);
        let dst = skills_root.join(slug);
        match &skill.bundle_dir {
            Some(dir_path) => copy_dir_recursive_with_override(
                dir_path,
                &dst,
                Some(("SKILL.md", &skill_md_bytes)),
                warnings,
            )?,
            None => {
                fs::create_dir_all(&dst).map_err(|e| SyncError::io(&dst, e))?;
                atomic_write(&dst.join("SKILL.md"), &skill_md_bytes)?;
            }
        }
    }
    Ok(())
}

/// Stage a `CanonicalPlugin` into a native Antigravity plugin directory (passes `agy plugin validate --strict`).
pub fn stage_agy_plugin(
    plugin: &CanonicalPlugin,
    stage_dir: &Path,
    opts: &AdapterWriteOptions,
) -> Result<Vec<String>, SyncError> {
    let mut warnings = plugin.source_warnings.clone();
    fs::create_dir_all(stage_dir).map_err(|e| SyncError::io(stage_dir, e))?;

    let manifest = build_clean_plugin_manifest_json(plugin);
    write_sorted_json_object(&stage_dir.join("plugin.json"), manifest)?;

    write_staged_skills(plugin, stage_dir, opts, false, false, &mut warnings)?;

    if !plugin.agents.is_empty() {
        let agents_dir = stage_dir.join("agents");
        fs::create_dir_all(&agents_dir).map_err(|e| SyncError::io(&agents_dir, e))?;
        for (name, agent) in &plugin.agents {
            let (bytes, w) = render_agy_agent(agent, opts)?;
            warnings.extend(w);
            atomic_write(&agents_dir.join(format!("{name}.md")), &bytes)?;
        }
    }

    if !plugin.mcp_servers.is_empty() {
        let mut servers_map = Map::new();
        for (name, srv) in &plugin.mcp_servers {
            let rewritten = rewrite_canonical_mcp_var(srv, "CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT");
            match render_agy_mcp_entry(&rewritten, opts) {
                Ok((val, w)) => {
                    warnings.extend(w);
                    servers_map.insert(name.clone(), val);
                }
                Err(skip_reason) => {
                    warnings.push(format!(
                        "Plugin '{}' MCP '{name}': {skip_reason}",
                        plugin.name
                    ));
                }
            }
        }
        if !servers_map.is_empty() {
            let mut root = Map::new();
            root.insert("mcpServers".to_string(), Value::Object(servers_map));
            write_sorted_json_object(&stage_dir.join("mcp_config.json"), root)?;
        }
    }

    if !plugin.rules_files.is_empty() {
        write_consolidated_rules(
            &plugin.rules_files,
            &stage_dir.join("rules").join("AGENTS.md"),
        )?;
    }

    if plugin.hooks_file.is_some() {
        warnings.push(format!(
            "Plugin '{}' contains source hooks; omitted when cloning to Antigravity because hook JSON I/O contracts differ between harnesses",
            plugin.name
        ));
    }

    if plugin.skills.is_empty()
        && plugin.agents.is_empty()
        && plugin.mcp_servers.is_empty()
        && plugin.rules_files.is_empty()
    {
        warnings.push(format!(
            "Plugin '{}' has 0 skills, 0 agents, 0 MCP servers, and 0 rules (may be a harness-specific LSP or UI plugin)",
            plugin.name
        ));
    }

    copy_optional_doc_files(&plugin.source_dir, stage_dir)?;
    Ok(warnings)
}

/// Stage a `CanonicalPlugin` into a native Claude Code plugin bundle (`.claude-plugin/plugin.json`).
pub fn stage_claude_plugin(
    plugin: &CanonicalPlugin,
    stage_dir: &Path,
    opts: &AdapterWriteOptions,
) -> Result<Vec<String>, SyncError> {
    let mut warnings = plugin.source_warnings.clone();
    fs::create_dir_all(stage_dir).map_err(|e| SyncError::io(stage_dir, e))?;

    let manifest = build_clean_plugin_manifest_json(plugin);
    write_sorted_json_object(
        &stage_dir.join(".claude-plugin").join("plugin.json"),
        manifest,
    )?;

    write_staged_skills(plugin, stage_dir, opts, true, true, &mut warnings)?;

    if !plugin.agents.is_empty() {
        let agents_dir = stage_dir.join("agents");
        fs::create_dir_all(&agents_dir).map_err(|e| SyncError::io(&agents_dir, e))?;
        for (name, agent) in &plugin.agents {
            let (bytes, w) = render_claude_agent(agent, opts)?;
            warnings.extend(w);
            atomic_write(&agents_dir.join(format!("{name}.md")), &bytes)?;
        }
    }

    if !plugin.mcp_servers.is_empty() {
        let mut servers_map = Map::new();
        for (name, srv) in &plugin.mcp_servers {
            let rewritten = rewrite_canonical_mcp_var(srv, "PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT");
            match render_claude_mcp_entry(&rewritten, opts) {
                Ok((val, w)) => {
                    warnings.extend(w);
                    servers_map.insert(name.clone(), val);
                }
                Err(skip_reason) => {
                    warnings.push(format!(
                        "Plugin '{}' MCP '{name}': {skip_reason}",
                        plugin.name
                    ));
                }
            }
        }
        if !servers_map.is_empty() {
            let mut root = Map::new();
            root.insert("mcpServers".to_string(), Value::Object(servers_map));
            write_sorted_json_object(&stage_dir.join(".mcp.json"), root)?;
        }
    }

    if !plugin.rules_files.is_empty() {
        write_consolidated_rules(&plugin.rules_files, &stage_dir.join("CLAUDE.md"))?;
    }

    copy_optional_doc_files(&plugin.source_dir, stage_dir)?;
    Ok(warnings)
}

/// Stage a `CanonicalPlugin` into a portable Codex plugin bundle (`plugin.json` + `.codex-plugin/plugin.json`).
pub fn stage_codex_plugin(
    plugin: &CanonicalPlugin,
    stage_dir: &Path,
    opts: &AdapterWriteOptions,
) -> Result<Vec<String>, SyncError> {
    let mut warnings = plugin.source_warnings.clone();
    fs::create_dir_all(stage_dir).map_err(|e| SyncError::io(stage_dir, e))?;

    write_staged_skills(plugin, stage_dir, opts, false, false, &mut warnings)?;

    if !plugin.agents.is_empty() {
        let agents_dir = stage_dir.join("agents");
        fs::create_dir_all(&agents_dir).map_err(|e| SyncError::io(&agents_dir, e))?;
        for (name, agent) in &plugin.agents {
            let (bytes, w) = render_codex_agent_toml(agent)?;
            warnings.extend(w);
            atomic_write(&agents_dir.join(format!("{name}.toml")), &bytes)?;
        }
    }

    let mut wrote_mcp = false;
    if !plugin.mcp_servers.is_empty() {
        let mut servers_map = Map::new();
        for (name, srv) in &plugin.mcp_servers {
            match render_claude_mcp_entry(srv, opts) {
                Ok((val, w)) => {
                    warnings.extend(w);
                    servers_map.insert(name.clone(), val);
                }
                Err(skip_reason) => {
                    warnings.push(format!(
                        "Plugin '{}' MCP '{name}': {skip_reason}",
                        plugin.name
                    ));
                }
            }
        }
        if !servers_map.is_empty() {
            let mut root = Map::new();
            root.insert("mcpServers".to_string(), Value::Object(servers_map));
            write_sorted_json_object(&stage_dir.join(".mcp.json"), root)?;
            wrote_mcp = true;
        }
    }

    let mut manifest = build_clean_plugin_manifest_json(plugin);
    if !plugin.skills.is_empty() {
        manifest.insert("skills".to_string(), Value::String("./skills/".to_string()));
    }
    if wrote_mcp {
        manifest.insert(
            "mcpServers".to_string(),
            Value::String("./.mcp.json".to_string()),
        );
    }
    write_sorted_json_object(&stage_dir.join("plugin.json"), manifest.clone())?;
    write_sorted_json_object(
        &stage_dir.join(".codex-plugin").join("plugin.json"),
        manifest,
    )?;

    if !plugin.rules_files.is_empty() {
        write_consolidated_rules(&plugin.rules_files, &stage_dir.join("AGENTS.md"))?;
    }

    copy_optional_doc_files(&plugin.source_dir, stage_dir)?;
    Ok(warnings)
}

/// Stage a `CanonicalPlugin` into a local Pi package (`package.json` with `"pi"` block).
pub fn stage_pi_plugin(
    plugin: &CanonicalPlugin,
    stage_dir: &Path,
    opts: &AdapterWriteOptions,
) -> Result<Vec<String>, SyncError> {
    let mut warnings = plugin.source_warnings.clone();
    fs::create_dir_all(stage_dir).map_err(|e| SyncError::io(stage_dir, e))?;

    write_staged_skills(plugin, stage_dir, opts, true, false, &mut warnings)?;

    if !plugin.agents.is_empty() {
        let agents_dir = stage_dir.join("agents");
        fs::create_dir_all(&agents_dir).map_err(|e| SyncError::io(&agents_dir, e))?;
        for (name, agent) in &plugin.agents {
            let (bytes, w) = render_pi_agent_md(agent)?;
            warnings.extend(w);
            atomic_write(&agents_dir.join(format!("{name}.md")), &bytes)?;
        }
    }

    if !plugin.mcp_servers.is_empty() {
        let mut servers_map = Map::new();
        for (name, srv) in &plugin.mcp_servers {
            match render_pi_mcp_entry(srv, opts) {
                Ok((val, w)) => {
                    warnings.extend(w);
                    servers_map.insert(name.clone(), val);
                }
                Err(skip_reason) => {
                    warnings.push(format!(
                        "Plugin '{}' MCP '{name}': {skip_reason}",
                        plugin.name
                    ));
                }
            }
        }
        if !servers_map.is_empty() {
            let mut root = Map::new();
            root.insert("mcpServers".to_string(), Value::Object(servers_map));
            write_sorted_json_object(&stage_dir.join("mcp.json"), root)?;
            warnings.push(format!(
                "Plugin '{}' includes MCP server(s) saved to packages/{}/mcp.json; Pi's built-in MCP loader reads top-level mcp.json",
                plugin.name, plugin.name
            ));
        }
    }

    let mut copied_exts = false;
    if !plugin.pi_extension_files.is_empty() {
        let ext_dir = stage_dir.join("extensions");
        fs::create_dir_all(&ext_dir).map_err(|e| SyncError::io(&ext_dir, e))?;
        for src_ext in &plugin.pi_extension_files {
            if let Some(fname) = src_ext.file_name() {
                let bytes = fs::read(src_ext).map_err(|e| SyncError::io(src_ext, e))?;
                atomic_write(&ext_dir.join(fname), &bytes)?;
                copied_exts = true;
            }
        }
    }

    let mut pkg = Map::new();
    pkg.insert("name".to_string(), Value::String(plugin.name.clone()));
    pkg.insert("version".to_string(), Value::String(plugin.version.clone()));
    if let Some(ref desc) = plugin.description {
        pkg.insert("description".to_string(), Value::String(desc.clone()));
    }
    let mut pi_block = Map::new();
    if !plugin.skills.is_empty() {
        pi_block.insert(
            "skills".to_string(),
            Value::Array(vec![Value::String("./skills".to_string())]),
        );
    }
    if copied_exts {
        pi_block.insert(
            "extensions".to_string(),
            Value::Array(vec![Value::String("./extensions".to_string())]),
        );
    }
    pkg.insert("pi".to_string(), Value::Object(pi_block));
    write_sorted_json_object(&stage_dir.join("package.json"), pkg)?;

    if !plugin.rules_files.is_empty() {
        write_consolidated_rules(&plugin.rules_files, &stage_dir.join("AGENTS.md"))?;
    }
    copy_optional_doc_files(&plugin.source_dir, stage_dir)?;
    Ok(warnings)
}

/// Stage a `CanonicalPlugin`'s declarative bundle for OpenCode (`plugins/<name>/`) and report
/// whether a bundle directory should be created alongside any native `.opencode/plugins/*.js|ts` files.
pub fn stage_opencode_plugin(
    plugin: &CanonicalPlugin,
    stage_dir: &Path,
    opts: &AdapterWriteOptions,
) -> Result<(bool, Vec<String>), SyncError> {
    let mut warnings = plugin.source_warnings.clone();
    let has_declarative = !plugin.skills.is_empty()
        || !plugin.agents.is_empty()
        || !plugin.mcp_servers.is_empty()
        || !plugin.rules_files.is_empty();

    if !has_declarative && !plugin.opencode_plugin_files.is_empty() {
        return Ok((false, warnings));
    }

    fs::create_dir_all(stage_dir).map_err(|e| SyncError::io(stage_dir, e))?;
    let manifest = build_clean_plugin_manifest_json(plugin);
    write_sorted_json_object(&stage_dir.join("plugin.json"), manifest)?;

    write_staged_skills(plugin, stage_dir, opts, false, false, &mut warnings)?;

    if !plugin.agents.is_empty() {
        let agents_dir = stage_dir.join("agents");
        fs::create_dir_all(&agents_dir).map_err(|e| SyncError::io(&agents_dir, e))?;
        let schema = match opts.opencode_schema {
            OpenCodeSchema::V1 => OpenCodeSchema::V1,
            OpenCodeSchema::V2 | OpenCodeSchema::Auto => OpenCodeSchema::V2,
        };
        for (name, agent) in &plugin.agents {
            let (bytes, w) = render_opencode_agent_md(agent, schema)?;
            warnings.extend(w);
            atomic_write(&agents_dir.join(format!("{name}.md")), &bytes)?;
        }
    }

    if !plugin.mcp_servers.is_empty() {
        let schema = match opts.opencode_schema {
            OpenCodeSchema::V1 => OpenCodeSchema::V1,
            OpenCodeSchema::V2 | OpenCodeSchema::Auto => OpenCodeSchema::V2,
        };
        let mut servers_map = Map::new();
        for (name, srv) in &plugin.mcp_servers {
            match render_opencode_mcp_entry(srv, opts, schema) {
                Ok((val, w)) => {
                    warnings.extend(w);
                    servers_map.insert(name.clone(), val);
                }
                Err(skip_reason) => {
                    warnings.push(format!(
                        "Plugin '{}' MCP '{name}': {skip_reason}",
                        plugin.name
                    ));
                }
            }
        }
        if !servers_map.is_empty() {
            let mut mcp_root = Map::new();
            match schema {
                OpenCodeSchema::V2 | OpenCodeSchema::Auto => {
                    let mut inner = Map::new();
                    inner.insert("servers".to_string(), Value::Object(servers_map));
                    mcp_root.insert("mcp".to_string(), Value::Object(inner));
                }
                OpenCodeSchema::V1 => {
                    mcp_root.insert("mcp".to_string(), Value::Object(servers_map));
                }
            }
            write_sorted_json_object(&stage_dir.join("opencode.json"), mcp_root)?;
        }
    }

    if !plugin.rules_files.is_empty() {
        write_consolidated_rules(&plugin.rules_files, &stage_dir.join("AGENTS.md"))?;
    }

    if plugin.opencode_plugin_files.is_empty() {
        warnings.push(format!(
            "Plugin '{}' cloned to plugins/{}/ (OpenCode natively executes .js/.ts modules in plugins/; declarative skills/agents/MCP are stored inside the bundle)",
            plugin.name, plugin.name
        ));
    }

    copy_optional_doc_files(&plugin.source_dir, stage_dir)?;
    Ok((true, warnings))
}

/// Shared non-destructive, idempotent directory-plugin sync engine used by AGY, Claude, Codex, and Pi.
#[allow(clippy::too_many_arguments)]
pub fn apply_dir_plugins_sync<TargetFn, StageFn, RegisterFn, PruneFn>(
    plugins: &BTreeMap<String, CanonicalPlugin>,
    target_harness: Harness,
    existing_target_names: &BTreeSet<String>,
    manifest: &mut SyncManifest,
    opts: &AdapterWriteOptions,
    mut target_dir_fn: TargetFn,
    mut stage_fn: StageFn,
    mut register_fn: RegisterFn,
    mut prune_fn: PruneFn,
) -> Result<CategoryReport, SyncError>
where
    TargetFn: FnMut(&CanonicalPlugin) -> (PathBuf, Option<String>),
    StageFn: FnMut(&CanonicalPlugin, &Path) -> Result<Vec<String>, SyncError>,
    RegisterFn: FnMut(&CanonicalPlugin, &Path) -> Result<(), SyncError>,
    PruneFn: FnMut(&str, &ManagedPlugin) -> Result<(), SyncError>,
{
    let mut report = CategoryReport::default();
    let mut active_names = HashSet::new();

    for (name, plugin) in plugins {
        if let PluginCompatibility::Incompatible { reason } =
            check_plugin_compatibility(plugin, target_harness)
        {
            report.items.push(ItemOutcome {
                name: name.clone(),
                action: ItemAction::SkippedUnsupported,
                detail: Some(reason),
            });
            continue;
        }

        active_names.insert(name.clone());
        let stage_tmp = tempfile::TempDir::new().map_err(|e| SyncError::io("<tempdir>", e))?;
        let stage_warnings = stage_fn(plugin, stage_tmp.path())?;
        report.warnings.extend(stage_warnings);

        let desired_hash = hash_directory_with_override(stage_tmp.path(), None)?;
        let (target_dir, registry_key) = target_dir_fn(plugin);
        let is_managed = manifest.plugins.contains_key(name);
        let target_exists = !opts.assume_empty_target && target_dir.exists();
        let confirmed = opts.confirmed_overwrites.plugins.contains(name);
        let existing_elsewhere =
            !target_exists && !opts.assume_empty_target && existing_target_names.contains(name);

        let summary_detail = format!(
            "v{}, {} skill(s), {} agent(s), {} MCP",
            plugin.version,
            plugin.skills.len(),
            plugin.agents.len(),
            plugin.mcp_servers.len()
        );

        if existing_elsewhere && !opts.can_overwrite(is_managed, confirmed) {
            let msg = format!(
                "Plugin '{name}' already exists in target harness and was not confirmed for overwrite; confirm overwrite or pass --force"
            );
            report.warnings.push(msg.clone());
            report.items.push(ItemOutcome {
                name: name.clone(),
                action: ItemAction::SkippedConflict,
                detail: Some(msg),
            });
            continue;
        }

        if !target_exists {
            if !opts.dry_run {
                let mut copy_warns = Vec::new();
                copy_dir_recursive_with_override(
                    stage_tmp.path(),
                    &target_dir,
                    None,
                    &mut copy_warns,
                )?;
                report.warnings.extend(copy_warns);
                register_fn(plugin, &target_dir)?;
                manifest.plugins.insert(
                    name.clone(),
                    ManagedPlugin {
                        hash: desired_hash,
                        version: Some(plugin.version.clone()),
                        registry_key,
                        entries: vec![name.clone()],
                    },
                );
            }
            report.items.push(ItemOutcome {
                name: name.clone(),
                action: if existing_elsewhere {
                    ItemAction::Updated
                } else {
                    ItemAction::Created
                },
                detail: if existing_elsewhere && !is_managed && opts.force {
                    Some(format!(
                        "adopted existing plugin via --force ({summary_detail})"
                    ))
                } else if existing_elsewhere && confirmed {
                    Some(format!(
                        "overwrote existing plugin (user confirmed: {summary_detail})"
                    ))
                } else {
                    Some(summary_detail)
                },
            });
        } else {
            let existing_hash = hash_directory_with_override(&target_dir, None)?;
            if existing_hash == desired_hash {
                if !opts.dry_run && is_managed {
                    register_fn(plugin, &target_dir)?;
                    manifest.plugins.insert(
                        name.clone(),
                        ManagedPlugin {
                            hash: desired_hash,
                            version: Some(plugin.version.clone()),
                            registry_key,
                            entries: vec![name.clone()],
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
                    fs::remove_dir_all(&target_dir).map_err(|e| SyncError::io(&target_dir, e))?;
                    let mut copy_warns = Vec::new();
                    copy_dir_recursive_with_override(
                        stage_tmp.path(),
                        &target_dir,
                        None,
                        &mut copy_warns,
                    )?;
                    report.warnings.extend(copy_warns);
                    register_fn(plugin, &target_dir)?;
                    manifest.plugins.insert(
                        name.clone(),
                        ManagedPlugin {
                            hash: desired_hash,
                            version: Some(plugin.version.clone()),
                            registry_key,
                            entries: vec![name.clone()],
                        },
                    );
                }
                report.items.push(ItemOutcome {
                    name: name.clone(),
                    action: ItemAction::Updated,
                    detail: if !is_managed && opts.force {
                        Some(format!(
                            "adopted existing plugin via --force ({summary_detail})"
                        ))
                    } else if confirmed && (!is_managed || opts.require_explicit_overwrite_confirm)
                    {
                        Some(format!(
                            "overwrote existing plugin (user confirmed: {summary_detail})"
                        ))
                    } else {
                        Some(summary_detail)
                    },
                });
            } else {
                let msg = format!(
                    "Plugin '{name}' already exists at {} and was not confirmed for overwrite; confirm overwrite or pass --force",
                    target_dir.display()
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
        let to_prune: Vec<(String, ManagedPlugin)> = manifest
            .plugins
            .iter()
            .filter(|(k, _)| !active_names.contains(*k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (name, managed) in to_prune {
            if !opts.dry_run {
                prune_fn(&name, &managed)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn loads_nested_manifest_skills_bare_mcp_and_deduplicates_symlink_rules() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // Nested skill listed in `.claude-plugin/plugin.json` (custom skills array layout)
        fs::create_dir_all(root.join("skills/engineering/unit-testing")).unwrap();
        fs::write(
            root.join("skills/engineering/unit-testing/SKILL.md"),
            "---\nname: unit-testing\ndescription: Test-driven dev\n---\nWrite tests first.\n",
        )
        .unwrap();

        // Bare `.mcp.json` without `mcpServers` wrapper (bare top-level server map)
        fs::write(
            root.join(".mcp.json"),
            serde_json::to_string_pretty(&json!({
                "docs-mcp": { "type": "http", "url": "https://docs.example.com/mcp" },
                "local-bin": { "type": "stdio", "command": "${CLAUDE_PLUGIN_ROOT}/bin/srv" }
            }))
            .unwrap(),
        )
        .unwrap();

        // Symlinked AGENTS.md -> CLAUDE.md (deduplicated by canonical path)
        fs::write(root.join("CLAUDE.md"), "# Core Rules\nBe thorough.\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("CLAUDE.md"), root.join("AGENTS.md")).unwrap();

        let manifest: Map<String, Value> = serde_json::from_value(json!({
            "name": "demo-plugin",
            "version": "1.2.3",
            "skills": ["./skills/engineering/unit-testing"]
        }))
        .unwrap();

        let contents = load_plugin_contents_from_dir(root, Some(&manifest), false).unwrap();
        assert!(contents.skills.contains_key("unit-testing"));
        assert_eq!(contents.mcp_servers.len(), 2);
        assert!(contents.mcp_servers.contains_key("docs-mcp"));
        assert!(contents.mcp_servers.contains_key("local-bin"));
        // Deduplicated symlink rule file -> only 1 rule entry!
        assert_eq!(contents.rules_files.len(), 1);

        // Verify `${CLAUDE_PLUGIN_ROOT}` -> `${PLUGIN_ROOT}` rewrite
        let rewritten = rewrite_canonical_mcp_var(
            contents.mcp_servers.get("local-bin").unwrap(),
            "CLAUDE_PLUGIN_ROOT",
            "PLUGIN_ROOT",
        );
        match rewritten.transport {
            crate::model::CanonicalMcpTransport::Stdio { command, .. } => {
                assert_eq!(command, "${PLUGIN_ROOT}/bin/srv");
            }
            _ => panic!("expected stdio"),
        }
    }
}
