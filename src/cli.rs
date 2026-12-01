use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

use crate::model::{Harness, OpenCodeSchema};

/// `harness-sync`: Multi-harness config sync across Claude Code, Antigravity,
/// Codex CLI, Pi Coding Agent, and OpenCode.
///
/// Running without a subcommand performs a sync from `claude` to `agy` in `global` scope by default.
#[derive(Debug, Parser)]
#[command(
    name = "harness-sync",
    version = crate::update::CLI_VERSION,
    about = "Sync skills, agents, MCP configs, installed plugins, and instruction files across Claude Code, Antigravity, Codex, Pi, and OpenCode",
    long_about = "harness-sync syncs skills, custom subagents, MCP server configurations, \
                  installed plugins, and instruction files (CLAUDE.md / AGENTS.md) between coding-agent \
                  harnesses (claude, agy, codex, pi, opencode) across Global, Project (Workspace), and \
                  Local scopes, verifying official-docs minimum harness versions.\n\n\
                  Subcommands include tui, sync, status, doctor, versions, and update (self-update from Git).\n\
                  Default behavior (no subcommand): syncs --from claude --to agy in Global scope."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    #[command(flatten)]
    pub common: CommonArgs,

    #[command(flatten)]
    pub sync_opts: SyncFlags,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Launch the interactive TUI to pick harnesses, scope, options, and tick items to sync.
    Tui {
        #[command(flatten)]
        common: CommonArgs,
        #[command(flatten)]
        sync_opts: SyncFlags,
    },
    /// Sync skills, agents, MCP configs, and plugins between harnesses (default when flags are passed).
    Sync {
        #[command(flatten)]
        common: CommonArgs,
        #[command(flatten)]
        sync_opts: SyncFlags,
    },
    /// Show resolved paths, sync state, drift, and shadowing warnings (read-only).
    Status {
        #[command(flatten)]
        common: CommonArgs,
    },
    /// Validate harness configs and installed CLI versions (read-only).
    Doctor {
        #[command(flatten)]
        common: CommonArgs,
        /// Exit 0 even if errors are found (report only).
        #[arg(long)]
        warn_only: bool,
    },
    /// Check installed CLI versions against official documentation minimum requirements.
    Versions {
        #[command(flatten)]
        common: CommonArgs,
    },
    /// Fetch and install the latest version of harness-sync from Git.
    Update {
        /// Check for updates without cloning, building, or replacing the binary.
        #[arg(long, visible_alias = "dry-run")]
        check: bool,
        /// Rebuild and reinstall even if the target commit appears up to date.
        #[arg(long)]
        force: bool,
        /// Git repository URL to fetch updates from.
        #[arg(long, env = "HARNESS_SYNC_REPO_URL", default_value = crate::update::DEFAULT_REPO_URL, value_name = "URL")]
        repo: String,
        /// Specific branch or tag to install (defaults to remote default branch / main).
        #[arg(long = "ref", env = "HARNESS_SYNC_REPO_REF", value_name = "BRANCH|TAG")]
        git_ref: Option<String>,
        /// Install the highest semantic version tag (e.g. vX.Y.Z) instead of the default branch.
        #[arg(long, conflicts_with = "git_ref")]
        latest_tag: bool,
        /// Override destination directory for the updated harness-sync binary.
        #[arg(long, env = "HARNESS_SYNC_INSTALL_DIR", value_name = "DIR")]
        install_dir: Option<PathBuf>,
        /// Output machine-readable JSON instead of human-formatted text.
        #[arg(long)]
        json: bool,
        /// Increase output detail.
        #[arg(short = 'v', long)]
        verbose: bool,
        /// Suppress non-error output.
        #[arg(short = 'q', long)]
        quiet: bool,
    },
}

/// Scope, harness, and path options shared across subcommands.
#[derive(Debug, Clone, Args, Default)]
pub struct CommonArgs {
    /// Source harness to read configs from (default: claude).
    #[arg(long, value_enum)]
    pub from: Option<Harness>,

    /// Comma-separated target harness(es) to write configs to (default: agy).
    #[arg(long, value_enum, value_delimiter = ',')]
    pub to: Option<Vec<Harness>>,

    /// Configuration scope to operate on: global (default), project, local, or all.
    #[arg(long, value_enum)]
    pub scope: Option<Scope>,

    /// Shortcut to operate on project (workspace) scope. Optionally pass a directory path
    /// (defaults to current working directory when flag is given without a value).
    #[arg(short = 'p', long = "project", value_name = "DIR", num_args = 0..=1, default_missing_value = ".")]
    pub project: Option<PathBuf>,

    /// Comma-separated subset of categories to process: skills, agents, mcp, plugins, instructions.
    #[arg(long, value_enum, value_delimiter = ',')]
    pub only: Option<Vec<Category>>,

    /// Target OpenCode config schema version: v2 (default, opencode >= 2.0.0), v1 (opencode 1.x), or auto.
    #[arg(long, value_enum)]
    pub opencode_schema: Option<OpenCodeSchema>,

    /// Skip checking installed harness CLI versions against official minimum requirements.
    #[arg(long)]
    pub skip_version_check: bool,

    /// Fail if a source or target harness CLI binary is missing from PATH (outdated installed binaries already fail by default).
    #[arg(long)]
    pub strict_version: bool,

    /// In Global scope, also include Claude local-scope MCP servers from ~/.claude.json
    /// projects[$HOME].mcpServers (Project/Local scopes always include projects[<dir>].mcpServers).
    #[arg(long)]
    pub include_local_mcp: bool,

    /// Also convert legacy commands/prompts files (Claude commands/*.md, Pi prompts/*.md) into skills.
    #[arg(long)]
    pub include_commands: bool,

    /// Also sync claude.ai account-synced skills from ~/.claude/skills/synced/.
    #[arg(long)]
    pub include_synced_skills: bool,

    /// Include installed plugins that are disabled in source harness settings/config (skipped by default).
    #[arg(long)]
    pub include_disabled_plugins: bool,

    /// Include built-in/bundled runtime plugins (e.g. Codex openai-bundled / openai-primary-runtime).
    #[arg(long)]
    pub include_builtin_plugins: bool,

    /// Agent file layout for Antigravity: flat (agents/<name>.md) or dir (agents/<name>/agent.md).
    #[arg(long, value_enum, default_value_t = AgentLayout::Flat)]
    pub agent_layout: AgentLayout,

    /// Output machine-readable JSON instead of human-formatted text.
    #[arg(long)]
    pub json: bool,

    /// Increase output detail.
    #[arg(short = 'v', long)]
    pub verbose: bool,

    /// Suppress non-error output.
    #[arg(short = 'q', long)]
    pub quiet: bool,

    /// Override Claude config directory (default: $CLAUDE_CONFIG_DIR or ~/.claude).
    #[arg(long, env = "CLAUDE_CONFIG_DIR", value_name = "DIR")]
    pub claude_home: Option<PathBuf>,

    /// Override Claude global JSON path (default: $CLAUDE_CONFIG_DIR/.claude.json or ~/.claude.json).
    #[arg(long, value_name = "FILE")]
    pub claude_json: Option<PathBuf>,

    /// Override Antigravity global config directory (default: ~/.gemini/config).
    #[arg(long, value_name = "DIR")]
    pub agy_global_dir: Option<PathBuf>,

    /// Override Antigravity CLI directory for shadowing checks / --also-cli-skills (default: ~/.gemini/antigravity-cli).
    #[arg(long, value_name = "DIR")]
    pub agy_cli_dir: Option<PathBuf>,

    /// Override Codex home directory (default: $CODEX_HOME or ~/.codex).
    #[arg(long, env = "CODEX_HOME", value_name = "DIR")]
    pub codex_home: Option<PathBuf>,

    /// Override Codex global skills directory (default: ~/.agents/skills).
    #[arg(long, value_name = "DIR")]
    pub codex_skills_dir: Option<PathBuf>,

    /// Override Pi global agent directory (default: $PI_CODING_AGENT_DIR or ~/.pi/agent).
    #[arg(long, env = "PI_CODING_AGENT_DIR", value_name = "DIR")]
    pub pi_agent_dir: Option<PathBuf>,

    /// Override OpenCode global config directory (default: $OPENCODE_CONFIG_DIR or ~/.config/opencode).
    #[arg(long, env = "OPENCODE_CONFIG_DIR", value_name = "DIR")]
    pub opencode_config_dir: Option<PathBuf>,

    /// Override sync manifest state directory (default: ~/.local/state/harness-sync).
    #[arg(long, env = "HARNESS_SYNC_STATE_DIR", value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
}

/// Flags specific to the `sync` operation.
#[derive(Debug, Clone, Args, Default)]
pub struct SyncFlags {
    /// Preview all planned actions without modifying any files.
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Overwrite pre-existing native target items not managed by harness-sync.
    #[arg(long)]
    pub force: bool,

    /// Delete previously synced items that no longer exist in source harness (never deletes native items).
    #[arg(long)]
    pub prune: bool,

    /// When targeting Antigravity in global scope, also mirror synced skills to ~/.gemini/antigravity-cli/skills/.
    #[arg(long)]
    pub also_cli_skills: bool,

    /// Translate known agent tool names to target harness tool names (for Antigravity, tools are safely omitted unless set).
    #[arg(long)]
    pub map_tools: bool,

    /// Convert unsupported legacy SSE MCP servers into stdio entries via `npx -y mcp-remote`.
    #[arg(long)]
    pub bridge_sse: bool,

    /// Expand `${VAR}` / `${VAR:-default}` references in MCP configs using current environment variables.
    #[arg(long)]
    pub expand_env: bool,

    /// Copy SKILL.md files verbatim without sanitizing harness-specific frontmatter fields.
    #[arg(long)]
    pub raw_skills: bool,

    /// Force-remove all existing target configs (for selected categories/scopes) before syncing,
    /// prompting [y/N] with a detailed notice before running each target harness.
    #[arg(long, visible_alias = "force-clean")]
    pub clean: bool,

    /// Automatically confirm prompts (e.g. skip [y/N] confirmation when using --clean).
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Global user config
    Global,
    /// Workspace/project config
    Project,
    /// Workspace/project config plus Claude local-scoped MCPs
    Local,
    /// Both Global and Project scopes
    All,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ValueEnum, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Skills,
    Agents,
    Mcp,
    Plugins,
    #[value(alias = "rules", alias = "agents-md", alias = "claude-md")]
    Instructions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AgentLayout {
    /// Write agents to agents/<name>.md
    #[default]
    Flat,
    /// Write agents to agents/<name>/agent.md
    Dir,
}

/// Optional per-category allowlists of item names selected for syncing (used by the TUI checklist).
/// `None` means sync all discovered items; `Some(set)` syncs only items whose name is in `set`.
#[derive(Debug, Clone, Default)]
pub struct SelectedItems {
    pub skills: Option<BTreeSet<String>>,
    pub agents: Option<BTreeSet<String>>,
    pub mcp: Option<BTreeSet<String>>,
    pub plugins: Option<BTreeSet<String>>,
    pub instructions: Option<BTreeSet<String>>,
}

/// Resolved, ready-to-execute options for a sync / status / doctor / versions run.
#[derive(Debug, Clone)]
pub struct SyncOptions {
    pub from: Harness,
    pub to: Vec<Harness>,
    pub scope: Scope,
    pub project_dir: Option<PathBuf>,
    pub categories: Vec<Category>,
    pub selected_items: SelectedItems,
    pub opencode_schema: OpenCodeSchema,
    pub skip_version_check: bool,
    pub strict_version: bool,
    pub dry_run: bool,
    pub force: bool,
    pub prune: bool,
    pub clean: bool,
    pub yes: bool,
    pub include_local_mcp: bool,
    pub include_commands: bool,
    pub include_synced_skills: bool,
    pub include_disabled_plugins: bool,
    pub include_builtin_plugins: bool,
    pub also_cli_skills: bool,
    pub agent_layout: AgentLayout,
    pub map_tools: bool,
    pub bridge_sse: bool,
    pub expand_env: bool,
    pub raw_skills: bool,
    pub json: bool,
    pub verbose: bool,
    pub quiet: bool,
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

impl CommonArgs {
    /// Merge top-level and subcommand `CommonArgs` (subcommand overrides top-level when set).
    pub fn merge_with(&self, sub: &CommonArgs) -> CommonArgs {
        CommonArgs {
            from: sub.from.or(self.from),
            to: sub.to.clone().or_else(|| self.to.clone()),
            scope: sub.scope.or(self.scope),
            project: sub.project.clone().or_else(|| self.project.clone()),
            only: sub.only.clone().or_else(|| self.only.clone()),
            opencode_schema: sub.opencode_schema.or(self.opencode_schema),
            skip_version_check: self.skip_version_check || sub.skip_version_check,
            strict_version: self.strict_version || sub.strict_version,
            include_local_mcp: self.include_local_mcp || sub.include_local_mcp,
            include_commands: self.include_commands || sub.include_commands,
            include_synced_skills: self.include_synced_skills || sub.include_synced_skills,
            include_disabled_plugins: self.include_disabled_plugins || sub.include_disabled_plugins,
            include_builtin_plugins: self.include_builtin_plugins || sub.include_builtin_plugins,
            agent_layout: if sub.agent_layout != AgentLayout::Flat {
                sub.agent_layout
            } else {
                self.agent_layout
            },
            json: self.json || sub.json,
            verbose: self.verbose || sub.verbose,
            quiet: self.quiet || sub.quiet,
            claude_home: sub.claude_home.clone().or_else(|| self.claude_home.clone()),
            claude_json: sub.claude_json.clone().or_else(|| self.claude_json.clone()),
            agy_global_dir: sub
                .agy_global_dir
                .clone()
                .or_else(|| self.agy_global_dir.clone()),
            agy_cli_dir: sub.agy_cli_dir.clone().or_else(|| self.agy_cli_dir.clone()),
            codex_home: sub.codex_home.clone().or_else(|| self.codex_home.clone()),
            codex_skills_dir: sub
                .codex_skills_dir
                .clone()
                .or_else(|| self.codex_skills_dir.clone()),
            pi_agent_dir: sub
                .pi_agent_dir
                .clone()
                .or_else(|| self.pi_agent_dir.clone()),
            opencode_config_dir: sub
                .opencode_config_dir
                .clone()
                .or_else(|| self.opencode_config_dir.clone()),
            state_dir: sub.state_dir.clone().or_else(|| self.state_dir.clone()),
        }
    }

    pub fn resolved_from(&self) -> Harness {
        self.from.unwrap_or(Harness::Claude)
    }

    pub fn resolved_to(&self) -> Vec<Harness> {
        match &self.to {
            Some(list) if !list.is_empty() => {
                let mut out = Vec::new();
                for h in list {
                    if !out.contains(h) {
                        out.push(*h);
                    }
                }
                out
            }
            _ => vec![Harness::Agy],
        }
    }

    pub fn resolved_scope(&self) -> Scope {
        match (self.scope, &self.project) {
            (Some(s), _) => s,
            (None, Some(_)) => Scope::Project,
            (None, None) => Scope::Global,
        }
    }

    pub fn resolved_categories(&self) -> Vec<Category> {
        match &self.only {
            Some(cats) if !cats.is_empty() => {
                let mut out = Vec::new();
                for c in cats {
                    if !out.contains(c) {
                        out.push(*c);
                    }
                }
                out
            }
            _ => vec![
                Category::Skills,
                Category::Agents,
                Category::Mcp,
                Category::Plugins,
                Category::Instructions,
            ],
        }
    }
}

impl SyncFlags {
    pub fn merge_with(&self, sub: &SyncFlags) -> SyncFlags {
        SyncFlags {
            dry_run: self.dry_run || sub.dry_run,
            force: self.force || sub.force,
            prune: self.prune || sub.prune,
            also_cli_skills: self.also_cli_skills || sub.also_cli_skills,
            map_tools: self.map_tools || sub.map_tools,
            bridge_sse: self.bridge_sse || sub.bridge_sse,
            expand_env: self.expand_env || sub.expand_env,
            raw_skills: self.raw_skills || sub.raw_skills,
            clean: self.clean || sub.clean,
            yes: self.yes || sub.yes,
        }
    }
}

impl SyncOptions {
    pub fn from_args(common: &CommonArgs, flags: &SyncFlags) -> Self {
        let scope = common.resolved_scope();
        let include_local_mcp = common.include_local_mcp || scope == Scope::Local;
        Self {
            from: common.resolved_from(),
            to: common.resolved_to(),
            scope,
            project_dir: common.project.clone(),
            categories: common.resolved_categories(),
            selected_items: SelectedItems::default(),
            opencode_schema: common.opencode_schema.unwrap_or(OpenCodeSchema::V2),
            skip_version_check: common.skip_version_check,
            strict_version: common.strict_version,
            dry_run: flags.dry_run,
            force: flags.force,
            prune: flags.prune,
            clean: flags.clean,
            yes: flags.yes,
            include_local_mcp,
            include_commands: common.include_commands,
            include_synced_skills: common.include_synced_skills,
            include_disabled_plugins: common.include_disabled_plugins,
            include_builtin_plugins: common.include_builtin_plugins,
            also_cli_skills: flags.also_cli_skills,
            agent_layout: common.agent_layout,
            map_tools: flags.map_tools,
            bridge_sse: flags.bridge_sse,
            expand_env: flags.expand_env,
            raw_skills: flags.raw_skills,
            json: common.json,
            verbose: common.verbose,
            quiet: common.quiet,
            claude_home: common.claude_home.clone(),
            claude_json: common.claude_json.clone(),
            agy_global_dir: common.agy_global_dir.clone(),
            agy_cli_dir: common.agy_cli_dir.clone(),
            codex_home: common.codex_home.clone(),
            codex_skills_dir: common.codex_skills_dir.clone(),
            pi_agent_dir: common.pi_agent_dir.clone(),
            opencode_config_dir: common.opencode_config_dir.clone(),
            state_dir: common.state_dir.clone(),
        }
    }

    pub fn has_category(&self, cat: Category) -> bool {
        self.categories.contains(&cat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_cli_is_claude_to_agy_global_sync() {
        let cli = Cli::try_parse_from(["harness-sync"]).unwrap();
        assert!(cli.command.is_none());
        assert_eq!(cli.common.resolved_from(), Harness::Claude);
        assert_eq!(cli.common.resolved_to(), vec![Harness::Agy]);
        assert_eq!(cli.common.resolved_scope(), Scope::Global);
    }

    #[test]
    fn parses_multi_harness_fan_out_and_versions_subcommand() {
        let cli = Cli::try_parse_from([
            "harness-sync",
            "--from",
            "codex",
            "--to",
            "agy,pi,opencode,pi",
            "--opencode-schema",
            "v1",
        ])
        .unwrap();
        assert_eq!(cli.common.resolved_from(), Harness::Codex);
        assert_eq!(
            cli.common.resolved_to(),
            vec![Harness::Agy, Harness::Pi, Harness::Opencode]
        );
        assert_eq!(cli.common.opencode_schema, Some(OpenCodeSchema::V1));

        let vcli = Cli::try_parse_from(["harness-sync", "versions", "--json"]).unwrap();
        match vcli.command {
            Some(Command::Versions { common }) => assert!(common.json),
            _ => panic!("expected Versions subcommand"),
        }
    }

    #[test]
    fn project_flag_and_subcommands_still_parse_cleanly() {
        let cli = Cli::try_parse_from(["harness-sync", "-p"]).unwrap();
        assert_eq!(cli.common.resolved_scope(), Scope::Project);
        assert_eq!(cli.common.project, Some(PathBuf::from(".")));

        let cli2 = Cli::try_parse_from(["harness-sync", "status", "-p", "/tmp/repo"]).unwrap();
        match cli2.command {
            Some(Command::Status { common }) => {
                assert_eq!(common.resolved_scope(), Scope::Project);
                assert_eq!(common.project, Some(PathBuf::from("/tmp/repo")));
            }
            _ => panic!("expected Status"),
        }
    }

    #[test]
    fn parses_clean_force_clean_and_yes_flags() {
        let cli = Cli::try_parse_from(["harness-sync", "--clean"]).unwrap();
        assert!(cli.sync_opts.clean);
        assert!(!cli.sync_opts.yes);

        let cli_alias = Cli::try_parse_from(["harness-sync", "--force-clean", "-y"]).unwrap();
        assert!(cli_alias.sync_opts.clean);
        assert!(cli_alias.sync_opts.yes);

        let cli_sub = Cli::try_parse_from(["harness-sync", "sync", "--clean", "--yes"]).unwrap();
        match cli_sub.command {
            Some(Command::Sync { sync_opts, .. }) => {
                let merged = cli_sub.sync_opts.merge_with(&sync_opts);
                assert!(merged.clean);
                assert!(merged.yes);
            }
            _ => panic!("expected Sync subcommand"),
        }
    }

    #[test]
    fn parses_plugin_category_and_plugin_filter_flags() {
        let cli = Cli::try_parse_from([
            "harness-sync",
            "--only",
            "plugins",
            "--include-disabled-plugins",
            "--include-builtin-plugins",
        ])
        .unwrap();
        assert_eq!(cli.common.resolved_categories(), vec![Category::Plugins]);
        assert!(cli.common.include_disabled_plugins);
        assert!(cli.common.include_builtin_plugins);

        let default_cli = Cli::try_parse_from(["harness-sync"]).unwrap();
        assert_eq!(
            default_cli.common.resolved_categories(),
            vec![
                Category::Skills,
                Category::Agents,
                Category::Mcp,
                Category::Plugins,
                Category::Instructions,
            ]
        );

        for alias in ["instructions", "rules", "agents-md", "claude-md"] {
            let parsed = Cli::try_parse_from(["harness-sync", "--only", alias]).unwrap();
            assert_eq!(
                parsed.common.resolved_categories(),
                vec![Category::Instructions]
            );
        }
    }

    #[test]
    fn parses_tui_subcommand_with_prefilled_flags() {
        let cli = Cli::try_parse_from([
            "harness-sync",
            "tui",
            "--from",
            "codex",
            "--to",
            "agy,pi",
            "-p",
            "/tmp/repo",
            "--clean",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Tui { common, sync_opts }) => {
                let merged_common = cli.common.merge_with(&common);
                let merged_flags = cli.sync_opts.merge_with(&sync_opts);
                let opts = SyncOptions::from_args(&merged_common, &merged_flags);
                assert_eq!(opts.from, Harness::Codex);
                assert_eq!(opts.to, vec![Harness::Agy, Harness::Pi]);
                assert_eq!(opts.scope, Scope::Project);
                assert_eq!(opts.project_dir, Some(PathBuf::from("/tmp/repo")));
                assert!(opts.clean);
            }
            _ => panic!("expected Tui subcommand"),
        }
    }

    #[test]
    fn parses_update_subcommand_flags() {
        let cli = Cli::try_parse_from([
            "harness-sync",
            "update",
            "--check",
            "--force",
            "--repo",
            "https://example.com/custom/harness-sync.git",
            "--ref",
            "v0.2.0",
            "--install-dir",
            "/tmp/bin",
            "--json",
            "-v",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Update {
                check,
                force,
                repo,
                git_ref,
                latest_tag,
                install_dir,
                json,
                verbose,
                quiet,
            }) => {
                assert!(check);
                assert!(force);
                assert_eq!(repo, "https://example.com/custom/harness-sync.git");
                assert_eq!(git_ref.as_deref(), Some("v0.2.0"));
                assert!(!latest_tag);
                assert_eq!(install_dir, Some(PathBuf::from("/tmp/bin")));
                assert!(json);
                assert!(verbose);
                assert!(!quiet);
            }
            _ => panic!("expected Update subcommand"),
        }

        let cli_latest = Cli::try_parse_from(["harness-sync", "update", "--latest-tag"]).unwrap();
        match cli_latest.command {
            Some(Command::Update {
                latest_tag,
                repo,
                git_ref,
                ..
            }) => {
                assert!(latest_tag);
                assert!(git_ref.is_none());
                assert_eq!(repo, crate::update::DEFAULT_REPO_URL);
            }
            _ => panic!("expected Update subcommand"),
        }

        let conflict =
            Cli::try_parse_from(["harness-sync", "update", "--latest-tag", "--ref", "main"]);
        assert!(conflict.is_err());
    }
}
