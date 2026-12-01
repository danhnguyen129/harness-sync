use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::SyncError;
use crate::model::Harness;

/// Resolved filesystem paths for ANY supported harness in one scope (`global`, `project`, or `local`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessPaths {
    pub harness: Harness,
    pub scope_label: String,
    pub is_global: bool,
    /// Root config directory for this harness/scope (used as manifest ownership key).
    pub root_dir: PathBuf,
    /// Primary skills directory (read & write).
    pub skills_dir: PathBuf,
    /// Additional read-only skills directories (e.g., Codex legacy `~/.codex/skills/`).
    pub extra_read_skills_dirs: Vec<PathBuf>,
    /// Optional legacy commands / prompt templates directory (`commands/` or `prompts/`).
    pub commands_dir: Option<PathBuf>,
    /// Primary custom agents directory (read & write).
    pub agents_dir: PathBuf,
    /// Primary MCP configuration file (`~/.claude.json` / `.mcp.json` / `mcp_config.json` / `config.toml` / `mcp.json` / `opencode.json`).
    pub mcp_file: PathBuf,
    /// Primary installed plugins directory (cache/packages/plugins root).
    pub plugins_dir: PathBuf,
    /// Optional plugin installation registry file (e.g. Claude `~/.claude/plugins/installed_plugins.json`).
    pub plugin_registry_file: Option<PathBuf>,
    /// Optional harness settings/config file tracking plugin enablement or registration
    /// (e.g. Claude `settings.json`, AGY `config.json`, Codex `config.toml`, Pi `settings.json`, OpenCode `opencode.json`).
    pub plugin_config_file: Option<PathBuf>,
    /// For Claude: `~/.claude.json` (used for global user MCPs and project local MCPs).
    pub claude_json: Option<PathBuf>,
    /// For Claude: project path key inside `~/.claude.json["projects"]`.
    pub local_project_key: Option<PathBuf>,
    /// Settings files checked for disabled MCP servers (Claude).
    pub settings_files: Vec<PathBuf>,
    /// For Antigravity global scope: CLI-only high-priority skill folders for shadowing checks & `--also-cli-skills`.
    pub cli_skills_dir: Option<PathBuf>,
    pub shared_gemini_skills_dir: Option<PathBuf>,
    /// Project workspace root (for `.gitignore` checks).
    pub workspace_root: Option<PathBuf>,
    /// Target instruction / rules file written by sync (`CLAUDE.md` or `AGENTS.md`).
    pub instructions_file: PathBuf,
    /// Ordered candidate instruction / rules files checked when reading from a source harness.
    pub instructions_read_candidates: Vec<PathBuf>,
    /// Optional plugin marketplaces root (Claude `~/.claude/plugins/marketplaces/`).
    pub plugin_marketplaces_dir: Option<PathBuf>,
}

/// Overrides supplied via CLI flags or environment variables across all 5 harnesses.
#[derive(Debug, Clone, Default)]
pub struct PathOverrides {
    pub home_dir: Option<PathBuf>,
    pub claude_home: Option<PathBuf>,
    pub claude_json: Option<PathBuf>,
    pub agy_global_dir: Option<PathBuf>,
    pub agy_cli_dir: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub codex_skills_dir: Option<PathBuf>,
    pub pi_agent_dir: Option<PathBuf>,
    pub opencode_config_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
}

impl PathOverrides {
    pub fn home(&self) -> Result<PathBuf, SyncError> {
        if let Some(h) = &self.home_dir {
            return Ok(h.clone());
        }
        dirs::home_dir().ok_or(SyncError::HomeDirNotFound)
    }

    /// Resolve Claude's global config directory and global `.claude.json` path.
    ///
    /// Per official Claude Code docs:
    /// - Default: `~/.claude` and `~/.claude.json`
    /// - When `CLAUDE_CONFIG_DIR` (or `--claude-home`) is set: `<claude_home>` and
    ///   `<claude_home>/.claude.json` (unless `--claude-json` explicitly overrides it).
    pub fn resolve_claude_global(&self) -> Result<(PathBuf, PathBuf), SyncError> {
        let home = self.home()?;
        let (claude_home, custom_home) = match &self.claude_home {
            Some(p) if !p.as_os_str().is_empty() => (p.clone(), true),
            _ => (home.join(".claude"), false),
        };
        let claude_json = match &self.claude_json {
            Some(p) => p.clone(),
            None if custom_home => claude_home.join(".claude.json"),
            None => home.join(".claude.json"),
        };
        Ok((claude_home, claude_json))
    }

    pub fn resolve_agy_global(&self) -> Result<(PathBuf, PathBuf, PathBuf), SyncError> {
        let home = self.home()?;
        let agy_global = self
            .agy_global_dir
            .clone()
            .unwrap_or_else(|| home.join(".gemini").join("config"));
        let agy_cli = self
            .agy_cli_dir
            .clone()
            .unwrap_or_else(|| home.join(".gemini").join("antigravity-cli"));
        let shared_gemini_skills = home.join(".gemini").join("skills");
        Ok((agy_global, agy_cli, shared_gemini_skills))
    }

    pub fn resolve_codex_global(&self) -> Result<(PathBuf, PathBuf), SyncError> {
        let home = self.home()?;
        let codex_home = match &self.codex_home {
            Some(p) if !p.as_os_str().is_empty() => p.clone(),
            _ => home.join(".codex"),
        };
        let skills_dir = match &self.codex_skills_dir {
            Some(p) if !p.as_os_str().is_empty() => p.clone(),
            _ => home.join(".agents").join("skills"),
        };
        Ok((codex_home, skills_dir))
    }

    pub fn resolve_pi_global(&self) -> Result<PathBuf, SyncError> {
        let home = self.home()?;
        match &self.pi_agent_dir {
            Some(p) if !p.as_os_str().is_empty() => Ok(p.clone()),
            _ => Ok(home.join(".pi").join("agent")),
        }
    }

    pub fn resolve_opencode_global(&self) -> Result<PathBuf, SyncError> {
        let home = self.home()?;
        match &self.opencode_config_dir {
            Some(p) if !p.as_os_str().is_empty() => Ok(p.clone()),
            _ => Ok(home.join(".config").join("opencode")),
        }
    }

    pub fn resolve_state_dir(&self) -> Result<PathBuf, SyncError> {
        if let Some(d) = &self.state_dir {
            return Ok(d.clone());
        }
        let home = self.home()?;
        #[cfg(target_os = "windows")]
        {
            if let Some(local_data) = dirs::data_local_dir() {
                return Ok(local_data.join("harness-sync"));
            }
        }
        Ok(home.join(".local").join("state").join("harness-sync"))
    }
}

/// Resolve paths for `harness` in Global scope.
pub fn resolve_harness_global(
    harness: Harness,
    overrides: &PathOverrides,
) -> Result<HarnessPaths, SyncError> {
    let home = overrides.home()?;
    match harness {
        Harness::Claude => {
            let (claude_home, claude_json) = overrides.resolve_claude_global()?;
            let instr_file = claude_home.join("CLAUDE.md");
            Ok(HarnessPaths {
                harness,
                scope_label: "global".to_string(),
                is_global: true,
                skills_dir: claude_home.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: Some(claude_home.join("commands")),
                agents_dir: claude_home.join("agents"),
                mcp_file: claude_json.clone(),
                plugins_dir: claude_home.join("plugins").join("cache"),
                plugin_registry_file: Some(
                    claude_home.join("plugins").join("installed_plugins.json"),
                ),
                plugin_config_file: Some(claude_home.join("settings.json")),
                claude_json: Some(claude_json),
                local_project_key: Some(home),
                settings_files: vec![claude_home.join("settings.json")],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                workspace_root: None,
                instructions_read_candidates: vec![
                    instr_file.clone(),
                    claude_home.join("AGENTS.md"),
                ],
                instructions_file: instr_file,
                plugin_marketplaces_dir: Some(claude_home.join("plugins").join("marketplaces")),
                root_dir: claude_home,
            })
        }
        Harness::Agy => {
            let (agy_global, agy_cli, shared_gemini_skills) = overrides.resolve_agy_global()?;
            let instr_file = agy_global.join("AGENTS.md");
            let mut candidates = vec![instr_file.clone(), agy_global.join("GEMINI.md")];
            if agy_global.file_name().and_then(|n| n.to_str()) == Some("config") {
                if let Some(parent) = agy_global.parent() {
                    candidates.push(parent.join("AGENTS.md"));
                    candidates.push(parent.join("GEMINI.md"));
                }
            }
            Ok(HarnessPaths {
                harness,
                scope_label: "global".to_string(),
                is_global: true,
                skills_dir: agy_global.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: None,
                agents_dir: agy_global.join("agents"),
                mcp_file: agy_global.join("mcp_config.json"),
                plugins_dir: agy_global.join("plugins"),
                plugin_registry_file: None,
                plugin_config_file: Some(agy_global.join("config.json")),
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: Some(agy_cli.join("skills")),
                shared_gemini_skills_dir: Some(shared_gemini_skills),
                workspace_root: None,
                instructions_read_candidates: candidates,
                instructions_file: instr_file,
                plugin_marketplaces_dir: None,
                root_dir: agy_global,
            })
        }
        Harness::Codex => {
            let (codex_home, codex_skills) = overrides.resolve_codex_global()?;
            let instr_file = codex_home.join("AGENTS.md");
            Ok(HarnessPaths {
                harness,
                scope_label: "global".to_string(),
                is_global: true,
                skills_dir: codex_skills,
                extra_read_skills_dirs: vec![codex_home.join("skills")],
                commands_dir: None,
                agents_dir: codex_home.join("agents"),
                mcp_file: codex_home.join("config.toml"),
                plugins_dir: codex_home.join("plugins").join("cache"),
                plugin_registry_file: None,
                plugin_config_file: Some(codex_home.join("config.toml")),
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                workspace_root: None,
                instructions_read_candidates: vec![
                    instr_file.clone(),
                    codex_home.join("AGENTS.override.md"),
                ],
                instructions_file: instr_file,
                plugin_marketplaces_dir: None,
                root_dir: codex_home,
            })
        }
        Harness::Pi => {
            let pi_dir = overrides.resolve_pi_global()?;
            let instr_file = pi_dir.join("AGENTS.md");
            Ok(HarnessPaths {
                harness,
                scope_label: "global".to_string(),
                is_global: true,
                skills_dir: pi_dir.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: Some(pi_dir.join("prompts")),
                agents_dir: pi_dir.join("agents"),
                mcp_file: pi_dir.join("mcp.json"),
                plugins_dir: pi_dir.join("packages"),
                plugin_registry_file: None,
                plugin_config_file: Some(pi_dir.join("settings.json")),
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                workspace_root: None,
                instructions_read_candidates: vec![instr_file.clone(), pi_dir.join("CLAUDE.md")],
                instructions_file: instr_file,
                plugin_marketplaces_dir: None,
                root_dir: pi_dir,
            })
        }
        Harness::Opencode => {
            let oc_dir = overrides.resolve_opencode_global()?;
            let mcp_file = pick_opencode_global_config(&oc_dir);
            let instr_file = oc_dir.join("AGENTS.md");
            Ok(HarnessPaths {
                harness,
                scope_label: "global".to_string(),
                is_global: true,
                skills_dir: oc_dir.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: Some(oc_dir.join("commands")),
                agents_dir: oc_dir.join("agents"),
                plugin_config_file: Some(mcp_file.clone()),
                mcp_file,
                plugins_dir: oc_dir.join("plugins"),
                plugin_registry_file: None,
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                workspace_root: None,
                instructions_read_candidates: vec![instr_file.clone(), oc_dir.join("CLAUDE.md")],
                instructions_file: instr_file,
                plugin_marketplaces_dir: None,
                root_dir: oc_dir,
            })
        }
    }
}

/// Resolve paths for `harness` in Project (Workspace) or Local scope.
pub fn resolve_harness_project(
    harness: Harness,
    project_dir: Option<&Path>,
    scope_label: &str,
    overrides: &PathOverrides,
) -> Result<HarnessPaths, SyncError> {
    let raw_dir = match project_dir {
        Some(p) if p != Path::new(".") => p.to_path_buf(),
        _ => std::env::current_dir().map_err(|e| SyncError::io(".", e))?,
    };
    let abs_dir = if raw_dir.is_absolute() {
        raw_dir
    } else {
        std::env::current_dir()
            .map_err(|e| SyncError::io(".", e))?
            .join(raw_dir)
    };
    if !abs_dir.is_dir() {
        return Err(SyncError::ProjectDirNotFound(abs_dir));
    }

    match harness {
        Harness::Claude => {
            let (claude_home, claude_json) = overrides.resolve_claude_global()?;
            let claude_dir = abs_dir.join(".claude");
            let plugin_cfg = if scope_label == "local" {
                claude_dir.join("settings.local.json")
            } else {
                claude_dir.join("settings.json")
            };
            let (instr_file, instr_candidates) = if scope_label == "local" {
                let local_instr = abs_dir.join("CLAUDE.local.md");
                (
                    local_instr.clone(),
                    vec![
                        local_instr,
                        abs_dir.join("CLAUDE.md"),
                        claude_dir.join("CLAUDE.md"),
                    ],
                )
            } else {
                let proj_instr = abs_dir.join("CLAUDE.md");
                (
                    proj_instr.clone(),
                    vec![proj_instr, claude_dir.join("CLAUDE.md")],
                )
            };
            Ok(HarnessPaths {
                harness,
                scope_label: scope_label.to_string(),
                is_global: false,
                skills_dir: claude_dir.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: Some(claude_dir.join("commands")),
                agents_dir: claude_dir.join("agents"),
                mcp_file: abs_dir.join(".mcp.json"),
                plugins_dir: claude_home.join("plugins").join("cache"),
                plugin_registry_file: Some(
                    claude_home.join("plugins").join("installed_plugins.json"),
                ),
                plugin_config_file: Some(plugin_cfg),
                claude_json: Some(claude_json),
                local_project_key: Some(abs_dir.clone()),
                settings_files: vec![
                    claude_dir.join("settings.json"),
                    claude_dir.join("settings.local.json"),
                ],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                instructions_file: instr_file,
                instructions_read_candidates: instr_candidates,
                plugin_marketplaces_dir: Some(claude_home.join("plugins").join("marketplaces")),
                workspace_root: Some(abs_dir),
                root_dir: claude_dir,
            })
        }
        Harness::Agy => {
            let agy_dir = abs_dir.join(".agents");
            let instr_file = abs_dir.join("AGENTS.md");
            let instr_candidates = vec![
                instr_file.clone(),
                abs_dir.join("GEMINI.md"),
                agy_dir.join("AGENTS.md"),
                agy_dir.join("GEMINI.md"),
            ];
            Ok(HarnessPaths {
                harness,
                scope_label: scope_label.to_string(),
                is_global: false,
                skills_dir: agy_dir.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: None,
                agents_dir: agy_dir.join("agents"),
                mcp_file: agy_dir.join("mcp_config.json"),
                plugins_dir: agy_dir.join("plugins"),
                plugin_registry_file: None,
                plugin_config_file: None,
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                instructions_file: instr_file,
                instructions_read_candidates: instr_candidates,
                plugin_marketplaces_dir: None,
                workspace_root: Some(abs_dir),
                root_dir: agy_dir,
            })
        }
        Harness::Codex => {
            let codex_dir = abs_dir.join(".codex");
            let instr_file = abs_dir.join("AGENTS.md");
            let instr_candidates = vec![instr_file.clone(), abs_dir.join("AGENTS.override.md")];
            Ok(HarnessPaths {
                harness,
                scope_label: scope_label.to_string(),
                is_global: false,
                skills_dir: abs_dir.join(".agents").join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: None,
                agents_dir: codex_dir.join("agents"),
                mcp_file: codex_dir.join("config.toml"),
                plugins_dir: codex_dir.join("plugins"),
                plugin_registry_file: None,
                plugin_config_file: Some(codex_dir.join("config.toml")),
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                instructions_file: instr_file,
                instructions_read_candidates: instr_candidates,
                plugin_marketplaces_dir: None,
                workspace_root: Some(abs_dir),
                root_dir: codex_dir,
            })
        }
        Harness::Pi => {
            let pi_dir = abs_dir.join(".pi");
            let instr_file = abs_dir.join("AGENTS.md");
            let instr_candidates = vec![instr_file.clone()];
            Ok(HarnessPaths {
                harness,
                scope_label: scope_label.to_string(),
                is_global: false,
                skills_dir: pi_dir.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: Some(pi_dir.join("prompts")),
                agents_dir: pi_dir.join("agents"),
                mcp_file: pi_dir.join("mcp.json"),
                plugins_dir: pi_dir.join("packages"),
                plugin_registry_file: None,
                plugin_config_file: Some(pi_dir.join("settings.json")),
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                instructions_file: instr_file,
                instructions_read_candidates: instr_candidates,
                plugin_marketplaces_dir: None,
                workspace_root: Some(abs_dir),
                root_dir: pi_dir,
            })
        }
        Harness::Opencode => {
            let oc_dir = abs_dir.join(".opencode");
            let mcp_file = pick_opencode_project_config(&abs_dir);
            let instr_file = abs_dir.join("AGENTS.md");
            let instr_candidates = vec![instr_file.clone()];
            Ok(HarnessPaths {
                harness,
                scope_label: scope_label.to_string(),
                is_global: false,
                skills_dir: oc_dir.join("skills"),
                extra_read_skills_dirs: vec![],
                commands_dir: Some(oc_dir.join("commands")),
                agents_dir: oc_dir.join("agents"),
                plugin_config_file: Some(mcp_file.clone()),
                mcp_file,
                plugins_dir: oc_dir.join("plugins"),
                plugin_registry_file: None,
                claude_json: None,
                local_project_key: None,
                settings_files: vec![],
                cli_skills_dir: None,
                shared_gemini_skills_dir: None,
                instructions_file: instr_file,
                instructions_read_candidates: instr_candidates,
                plugin_marketplaces_dir: None,
                workspace_root: Some(abs_dir),
                root_dir: oc_dir,
            })
        }
    }
}

fn pick_opencode_global_config(oc_dir: &Path) -> PathBuf {
    let jsonc = oc_dir.join("opencode.jsonc");
    if jsonc.is_file() {
        return jsonc;
    }
    oc_dir.join("opencode.json")
}

fn pick_opencode_project_config(project_root: &Path) -> PathBuf {
    // OpenCode precedence: `.opencode/opencode.json(c)` overrides `<project>/opencode.json(c)`
    for candidate in [
        project_root.join(".opencode").join("opencode.jsonc"),
        project_root.join(".opencode").join("opencode.json"),
        project_root.join("opencode.jsonc"),
        project_root.join("opencode.json"),
    ] {
        if candidate.is_file() {
            return candidate;
        }
    }
    project_root.join("opencode.json")
}

/// Normalize a path string for map lookup (strip trailing slashes except root `/`).
pub fn normalize_path_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    let trimmed = s.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Find a matching project entry inside `~/.claude.json["projects"]`, handling trailing slashes
/// and macOS symlink canonicalization (`/var` <-> `/private/var`, `/tmp` <-> `/private/tmp`).
pub fn find_project_entry<'a>(
    projects: &'a serde_json::Map<String, serde_json::Value>,
    target_dir: &Path,
) -> Option<(&'a str, &'a serde_json::Value)> {
    let raw_key = normalize_path_key(target_dir);
    let canon_key = std::fs::canonicalize(target_dir)
        .ok()
        .map(|p| normalize_path_key(&p));

    for (k, v) in projects {
        let nk = normalize_path_key(Path::new(k));
        if nk == raw_key {
            return Some((k.as_str(), v));
        }
    }

    if let Some(ref ck) = canon_key {
        for (k, v) in projects {
            let nk = normalize_path_key(Path::new(k));
            if nk == *ck {
                return Some((k.as_str(), v));
            }
            if let Ok(key_canon) = std::fs::canonicalize(k) {
                if normalize_path_key(&key_canon) == *ck {
                    return Some((k.as_str(), v));
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn resolves_all_five_harnesses_global_and_project() {
        let tmp = TempDir::new().unwrap();
        let proj = tmp.path().join("repo");
        std::fs::create_dir_all(&proj).unwrap();

        let overrides = PathOverrides {
            home_dir: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };

        // Claude
        let cg = resolve_harness_global(Harness::Claude, &overrides).unwrap();
        assert_eq!(cg.skills_dir, tmp.path().join(".claude/skills"));
        assert_eq!(cg.mcp_file, tmp.path().join(".claude.json"));
        assert_eq!(cg.instructions_file, tmp.path().join(".claude/CLAUDE.md"));
        let cp =
            resolve_harness_project(Harness::Claude, Some(&proj), "project", &overrides).unwrap();
        assert_eq!(cp.instructions_file, proj.join("CLAUDE.md"));

        // Antigravity
        let ag = resolve_harness_global(Harness::Agy, &overrides).unwrap();
        assert_eq!(
            ag.mcp_file,
            tmp.path().join(".gemini/config/mcp_config.json")
        );
        assert_eq!(
            ag.instructions_file,
            tmp.path().join(".gemini/config/AGENTS.md")
        );
        let ap = resolve_harness_project(Harness::Agy, Some(&proj), "project", &overrides).unwrap();
        assert_eq!(ap.skills_dir, proj.join(".agents/skills"));
        assert_eq!(ap.instructions_file, proj.join("AGENTS.md"));

        // Codex
        let xg = resolve_harness_global(Harness::Codex, &overrides).unwrap();
        assert_eq!(xg.skills_dir, tmp.path().join(".agents/skills"));
        assert_eq!(xg.agents_dir, tmp.path().join(".codex/agents"));
        assert_eq!(xg.mcp_file, tmp.path().join(".codex/config.toml"));
        assert_eq!(xg.instructions_file, tmp.path().join(".codex/AGENTS.md"));
        let xp =
            resolve_harness_project(Harness::Codex, Some(&proj), "project", &overrides).unwrap();
        assert_eq!(xp.skills_dir, proj.join(".agents/skills"));
        assert_eq!(xp.agents_dir, proj.join(".codex/agents"));
        assert_eq!(xp.mcp_file, proj.join(".codex/config.toml"));
        assert_eq!(xp.instructions_file, proj.join("AGENTS.md"));

        // Pi
        let pg = resolve_harness_global(Harness::Pi, &overrides).unwrap();
        assert_eq!(pg.skills_dir, tmp.path().join(".pi/agent/skills"));
        assert_eq!(pg.agents_dir, tmp.path().join(".pi/agent/agents"));
        assert_eq!(pg.mcp_file, tmp.path().join(".pi/agent/mcp.json"));
        assert_eq!(pg.instructions_file, tmp.path().join(".pi/agent/AGENTS.md"));
        let pp = resolve_harness_project(Harness::Pi, Some(&proj), "project", &overrides).unwrap();
        assert_eq!(pp.mcp_file, proj.join(".pi/mcp.json"));
        assert_eq!(pp.instructions_file, proj.join("AGENTS.md"));

        // OpenCode
        let og = resolve_harness_global(Harness::Opencode, &overrides).unwrap();
        assert_eq!(og.skills_dir, tmp.path().join(".config/opencode/skills"));
        assert_eq!(og.agents_dir, tmp.path().join(".config/opencode/agents"));
        assert_eq!(
            og.mcp_file,
            tmp.path().join(".config/opencode/opencode.json")
        );
        assert_eq!(
            og.instructions_file,
            tmp.path().join(".config/opencode/AGENTS.md")
        );
        let op =
            resolve_harness_project(Harness::Opencode, Some(&proj), "project", &overrides).unwrap();
        assert_eq!(op.mcp_file, proj.join("opencode.json"));
        assert_eq!(op.instructions_file, proj.join("AGENTS.md"));
    }

    #[test]
    fn custom_claude_config_dir_moves_claude_json_too() {
        let overrides = PathOverrides {
            home_dir: Some(PathBuf::from("/fake/home")),
            claude_home: Some(PathBuf::from("/custom/claude-dir")),
            ..Default::default()
        };
        let (ch, cj) = overrides.resolve_claude_global().unwrap();
        assert_eq!(ch, PathBuf::from("/custom/claude-dir"));
        assert_eq!(cj, PathBuf::from("/custom/claude-dir/.claude.json"));
    }

    #[test]
    fn find_project_entry_handles_trailing_slash_and_canonical_paths() {
        let tmp = TempDir::new().unwrap();
        let mut projects = serde_json::Map::new();
        let key_with_slash = format!("{}/", tmp.path().display());
        projects.insert(key_with_slash.clone(), json!({"mcpServers": {"a": {}}}));

        let found = find_project_entry(&projects, tmp.path());
        assert!(found.is_some());
        assert_eq!(found.unwrap().0, key_with_slash);
    }
}
